//! A debug job's stream on `serve`'s side: the bytes of the job's debug adapter (its DAP on stdio) go up to the hub as
//! `stream-data` frames, and the hub's go down to it, each half with the credit window of the log. The adapter's end is a
//! [`Link`] the platform gives ([`super::platform::Platform::stream_listen`]: on a real machine a unix socket in the
//! attempt's folder, never a port, so the job's network stays closed). `serve` listens before the job's command starts,
//! and the job-exec of a debug job connects to it.
//!
//! **One owner of each thing.** The loop alone holds and changes an attempt's [`DebugStream`]. The reader thread owns the
//! up half (what it sent, what the hub took), and the writer thread owns the down half (what it wrote to the adapter,
//! which it credits after the write). The loop keeps no copy of either count. No timer: a thread wakes on the adapter's
//! bytes, the hub's credit or the hub's data, and nothing else.

use std::io;
use std::io::Write;
use std::sync::Arc;
use std::sync::mpsc;

use super::{Event, Next, Serve};
use hofr::{Frame, JobRef, MAX_CHUNK, StreamEnd};

/// How many bytes of a half may be sent and not yet credited by its receiver: the log's window.
pub const WINDOW: u64 = super::outbox::CREDIT_WINDOW;

/// The adapter's end of a stream: bytes both ways, shared by the stream's two threads.
pub trait Link: Send + Sync + 'static {
    /// Reads at most `buf.len()` bytes; 0 at the end of the stream. Blocks until bytes come or the link ends.
    fn read(&self, buf: &mut [u8]) -> io::Result<usize>;
    /// Writes all of `bytes`.
    fn write_all(&self, bytes: &[u8]) -> io::Result<()>;
    /// Ends the link both ways: a read or a write that waits returns.
    fn shutdown(&self);
}

/// The place where the adapter connects.
pub trait Listener: Send + Sync + 'static {
    /// Blocks until the adapter's end connects; an error when [`Listener::cancel`] ended the wait.
    fn accept(&self, b: &saman::Blocking) -> io::Result<Arc<dyn Link>>;
    /// Ends the wait of an `accept` (idempotent).
    fn cancel(&self, b: &saman::Blocking);
}

/// An attempt's debug stream. The loop is its one writer. Every state but [`DebugStream::None`] and
/// [`DebugStream::Ended`] ends when the hub closes it, the adapter goes, or the attempt leaves `serve` (the value drops).
pub(super) enum DebugStream {
    /// The attempt is not a debug job.
    None,
    /// The adapter has not connected: the job's command has not started, or its job-exec is on the way. ASKED: the hub
    /// sent `stream-open`.
    Waiting { asked: bool, listener: Wait },
    /// The adapter is connected and the hub has not asked: nothing reads it yet.
    Connected(Held),
    /// Joined: the two threads run.
    Up(Up),
    /// Over.
    Ended(StreamEnd),
}

/// The listener of a wait, once the job starts: dropping it ends the wait (idempotent after the adapter came).
pub(super) struct Wait(Option<Arc<dyn Listener>>);

impl Drop for Wait {
    fn drop(&mut self) {
        // on a thread of its own, since a cancel connects to the socket
        if let Some(l) = self.0.take()
            && let Err(e) = saman::spawn_thread("serve-stream-cancel", move |b| l.cancel(b))
        {
            annall::eline!("sleipnir serve: a debug stream's wait was not cancelled: {e}");
        }
    }
}

/// A connected adapter that nothing reads yet: dropping it ends it; [`Held::take`] hands it on.
pub(super) struct Held(Option<Arc<dyn Link>>);

impl Held {
    fn take(&mut self) -> Option<Arc<dyn Link>> {
        self.0.take()
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        if let Some(l) = &self.0 {
            l.shutdown();
        }
    }
}

/// The channels to the two threads of a joined stream. Dropping it ends it (the link shuts down).
pub(super) struct Up {
    credit: mpsc::Sender<u64>,
    down: mpsc::Sender<(u64, Vec<u8>)>,
    link: Arc<dyn Link>,
}

impl Drop for Up {
    fn drop(&mut self) {
        self.link.shutdown();
    }
}

impl DebugStream {
    /// The stream of an attempt of SPEC, at its admission.
    pub(super) fn of(spec: &forseti::JobSpec) -> DebugStream {
        match spec.derived.debug {
            Some(_) => DebugStream::Waiting {
                asked: false,
                listener: Wait(None),
            },
            None => DebugStream::None,
        }
    }

    /// The stream of an attempt that another `serve` started: its job-exec held a connection to that process, which is
    /// gone, so it ends its job.
    pub(super) fn adopted(spec: &forseti::JobSpec) -> DebugStream {
        match spec.derived.debug {
            Some(_) => DebugStream::Ended(StreamEnd::Io {
                error: "the runner's service started again".into(),
            }),
            None => DebugStream::None,
        }
    }
}

/// A frame from a stream thread to the loop; false when the loop is gone (the thread then ends).
fn say(events: &mpsc::Sender<Event>, f: Frame) -> bool {
    events.send(Event::Stream(f)).is_ok()
}

fn closed(r: &JobRef, why: StreamEnd) -> Frame {
    Frame::StreamClose { r: r.clone(), why }
}

/// The up half: the adapter's bytes, as `stream-data` frames, while the hub's credit lags by less than [`WINDOW`].
fn read_up(
    link: Arc<dyn Link>,
    r: JobRef,
    credit: mpsc::Receiver<u64>,
    events: mpsc::Sender<Event>,
) {
    let (mut sent, mut acked) = (0u64, 0u64);
    let mut buf = vec![0u8; MAX_CHUNK];
    loop {
        // the credit that came, without a wait; a dropped stream ends this thread
        loop {
            match credit.try_recv() {
                Ok(upto) => acked = acked.max(upto),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => return,
            }
        }
        // a full window waits for the hub's credit (an event), never for a time
        while sent.saturating_sub(acked) >= WINDOW {
            match credit.iter().next() {
                Some(upto) => acked = acked.max(upto),
                None => return,
            }
        }
        let room = (WINDOW - sent.saturating_sub(acked)).min(MAX_CHUNK as u64) as usize;
        let why = match link.read(&mut buf[..room]) {
            Ok(0) => StreamEnd::AdapterEnded,
            Ok(n) => {
                let frame = Frame::StreamData {
                    r: r.clone(),
                    offset: sent,
                    bytes: buf[..n].to_vec(),
                };
                sent += n as u64;
                if !say(&events, frame) {
                    return;
                }
                continue;
            }
            Err(e) => StreamEnd::Io {
                error: format!("the adapter's end: {e}"),
            },
        };
        // the loop drops a close of a stream that it no longer holds
        say(&events, closed(&r, why));
        return;
    }
}

/// The down half: the hub's bytes, in order, written to the adapter and credited to the hub once written.
fn write_down(
    link: Arc<dyn Link>,
    r: JobRef,
    down: mpsc::Receiver<(u64, Vec<u8>)>,
    events: mpsc::Sender<Event>,
) {
    let mut taken = 0u64;
    for (offset, bytes) in down.iter() {
        let why = if offset != taken {
            Some(StreamEnd::Protocol {
                what: format!("bytes at {offset}, and the next is {taken}"),
            })
        } else {
            link.write_all(&bytes).err().map(|e| StreamEnd::Io {
                error: format!("the adapter's end: {e}"),
            })
        };
        if let Some(why) = why {
            say(&events, closed(&r, why));
            return;
        }
        taken += bytes.len() as u64;
        let credit = Frame::StreamCredit {
            r: r.clone(),
            upto: taken,
        };
        if !say(&events, credit) {
            return;
        }
    }
}

/// The two threads of attempt R's stream over LINK.
fn join(link: Arc<dyn Link>, r: &JobRef, events: &mpsc::Sender<Event>) -> villa::Result<Up> {
    let (credit, credit_rx) = mpsc::channel();
    let (down, down_rx) = mpsc::channel();
    let up = Up {
        credit,
        down,
        link: link.clone(),
    };
    // a thread that does not start leaves no half a stream: the drop of `up` shuts the link and the other thread ends
    let (at, to, ev) = (link.clone(), r.clone(), events.clone());
    saman::spawn_thread("serve-stream-up", move |_b| read_up(at, to, credit_rx, ev))
        .map_err(|e| villa::Error::io(e.to_string()))?;
    let (to, ev) = (r.clone(), events.clone());
    saman::spawn_thread("serve-stream-down", move |_b| {
        write_down(link, to, down_rx, ev)
    })
    .map_err(|e| villa::Error::io(e.to_string()))?;
    Ok(up)
}

impl<W: Write + 'static> Serve<W> {
    /// The hub's stream frame F (`stream-open`, `stream-data`, `stream-credit`, `stream-close`).
    pub(super) fn stream_frame(&mut self, f: Frame) -> Next {
        match f {
            Frame::StreamOpen { r } => self.stream_open(r),
            Frame::StreamData { r, offset, bytes } => match self.stream_of(&r) {
                Some(DebugStream::Up(up)) => {
                    // a writer that ended has told the loop why: the bytes are of no use
                    drop(up.down.send((offset, bytes)));
                    Next::Go
                }
                // bytes that were on the way when the stream ended
                Some(DebugStream::Ended(_)) => Next::Go,
                Some(_) => {
                    let why = StreamEnd::Protocol {
                        what: "bytes before the stream was joined".into(),
                    };
                    self.end_stream(&r, why.clone());
                    self.send(&closed(&r, why))
                }
                None => self.send(&closed(&r, StreamEnd::NoAttempt)),
            },
            Frame::StreamCredit { r, upto } => {
                if let Some(DebugStream::Up(up)) = self.stream_of(&r) {
                    // a reader that ended has dropped its end: the credit is of no use
                    annall::done(up.credit.send(upto), "stream credit");
                }
                Next::Go
            }
            // the hub's close: the stream ends here with no frame back
            Frame::StreamClose { r, why } => {
                self.end_stream(&r, why);
                Next::Go
            }
            _ => Next::Go,
        }
    }

    /// The stream of attempt R; none: `serve` holds no such attempt.
    fn stream_of(&mut self, r: &JobRef) -> Option<&mut DebugStream> {
        self.live
            .get_mut(&(r.job.clone(), r.attempt))
            .filter(|l| l.meta.r == *r)
            .map(|l| &mut l.stream)
    }

    /// Attempt R's stream ends for WHY: the old state drops, which shuts its link or cancels its wait.
    fn end_stream(&mut self, r: &JobRef, why: StreamEnd) {
        if let Some(s) = self.stream_of(r)
            && !matches!(s, DebugStream::None | DebugStream::Ended(_))
        {
            *s = DebugStream::Ended(why);
        }
    }

    /// The hub asks for the adapter of attempt R. It is answered `stream-open` when the adapter is joined.
    fn stream_open(&mut self, r: JobRef) -> Next {
        let refused = match self.stream_of(&r) {
            None => StreamEnd::NoAttempt,
            Some(DebugStream::None) => StreamEnd::NotDebug,
            Some(DebugStream::Up(_)) | Some(DebugStream::Waiting { asked: true, .. }) => {
                // the stream that is there stays
                StreamEnd::Busy
            }
            Some(DebugStream::Ended(why)) => why.clone(),
            Some(DebugStream::Waiting { asked, .. }) => {
                *asked = true;
                return Next::Go;
            }
            Some(DebugStream::Connected(held)) => match held.take() {
                Some(link) => return self.join_stream(r, link),
                None => StreamEnd::Busy,
            },
        };
        self.send(&closed(&r, refused))
    }

    /// Attempt R's adapter and hub are both there: the threads start, and the hub hears it.
    fn join_stream(&mut self, r: JobRef, link: Arc<dyn Link>) -> Next {
        let joined = match &self.events {
            Some(events) => join(link, &r, events),
            None => Err(villa::Error::unavailable("this serve has no event channel")),
        };
        match joined {
            Ok(up) => {
                if let Some(s) = self.stream_of(&r) {
                    *s = DebugStream::Up(up);
                }
                self.send(&Frame::StreamOpen { r })
            }
            Err(e) => {
                let why = StreamEnd::Io {
                    error: e.message().to_string(),
                };
                if let Some(s) = self.stream_of(&r) {
                    *s = DebugStream::Ended(why.clone());
                }
                self.send(&closed(&r, why))
            }
        }
    }

    /// Attempt R's job starts with LISTENER for its adapter: a thread waits for the adapter to connect.
    pub(super) fn stream_listening(&mut self, r: &JobRef, listener: Arc<dyn Listener>) {
        if let Some(DebugStream::Waiting { listener: held, .. }) = self.stream_of(r) {
            held.0 = Some(listener);
            self.stream_wait(r);
        }
    }

    /// The thread that waits for attempt R's adapter on its listener. It needs the loop's events, which a `serve`
    /// driven by hand may not have yet.
    pub(super) fn stream_wait(&mut self, r: &JobRef) {
        let Some(events) = self.events.clone() else {
            return;
        };
        let Some(s) = self.stream_of(r) else {
            return;
        };
        let DebugStream::Waiting { listener: held, .. } = s else {
            return;
        };
        let Some(listener) = held.0.clone() else {
            return;
        };
        let at = r.clone();
        let started = saman::spawn_thread("serve-stream-wait", move |b| {
            let link = listener.accept(b).map_err(|e| e.to_string());
            saman::delivered(
                events.send(Event::StreamLink { r: at, link }),
                "a debug adapter's connection",
            );
        });
        if let Err(e) = started {
            self.end_stream(
                r,
                StreamEnd::Io {
                    error: format!("the wait for the adapter did not start: {e}"),
                },
            );
        }
    }

    /// A stream thread's event EV: the adapter connected, or a frame for the hub.
    pub(super) fn on_stream_event(&mut self, ev: Event) -> Next {
        match ev {
            Event::StreamLink { r, link } => self.on_stream_link(r, link),
            Event::Stream(f) => self.on_stream_frame(f),
            _ => Next::Go,
        }
    }

    /// The wait for attempt R's adapter ended with LINK.
    fn on_stream_link(&mut self, r: JobRef, link: Result<Arc<dyn Link>, String>) -> Next {
        let asked = match self.stream_of(&r) {
            Some(DebugStream::Waiting { asked, .. }) => *asked,
            // the stream ended while the adapter was coming
            _ => {
                if let Ok(link) = link {
                    link.shutdown();
                }
                return Next::Go;
            }
        };
        match link {
            Err(error) => {
                let why = StreamEnd::Io {
                    error: format!("the adapter did not connect: {error}"),
                };
                self.end_stream(&r, why.clone());
                if asked {
                    self.send(&closed(&r, why))
                } else {
                    Next::Go
                }
            }
            Ok(link) => {
                if asked {
                    self.join_stream(r, link)
                } else {
                    if let Some(s) = self.stream_of(&r) {
                        *s = DebugStream::Connected(Held(Some(link)));
                    }
                    Next::Go
                }
            }
        }
    }

    /// A stream thread's frame F for the hub: it goes only while its stream is joined.
    fn on_stream_frame(&mut self, f: Frame) -> Next {
        let Some(r) = f.job().cloned() else {
            return Next::Go;
        };
        if !matches!(self.stream_of(&r), Some(DebugStream::Up(_))) {
            return Next::Go;
        }
        if let Frame::StreamClose { why, .. } = &f {
            self.end_stream(&r, why.clone());
        }
        self.send(&f)
    }
}
