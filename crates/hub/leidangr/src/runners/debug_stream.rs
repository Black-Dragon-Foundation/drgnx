//! A debug job's stream on the jobs service's side: it carries the bytes between the hub's socket of one debug session
//! and the `stream-*` frames of the job's runner. The hub listens on a unix socket of its own for each session and the
//! service connects to it at the job's start, so the socket lives as long as the job.
//!
//! **One owner of each thing.** The queue's owner thread alone tells a relay what the runner said ([`Relays`]). The
//! relay's task alone holds its state ([`Machine`]): the bytes sent and credited each way. Each half has the credit
//! window of the runner's log, so a job that waits at a breakpoint sends nothing and nothing piles up. No timer: the task
//! wakes on the socket, or on the queue's word.
//!
//! **The end.** Each way a session ends has a typed reason ([`StreamEnd`]): the hub closed its socket (the job is
//! stopped), the adapter ended (the job ends by itself), the job ended, the runner's link was lost (the job is stopped),
//! or a fault of the protocol. A jobs service that starts again holds no hub's socket, so it stops each debug job
//! that it finds.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use hofr::{Frame, JobRef, MAX_CHUNK, StreamEnd};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

use super::link::Session;

/// How many bytes of a half may be sent and not yet credited by its receiver: the log's window.
const WINDOW: u64 = sleipnir::serve::stream::WINDOW;

/// What the queue's owner tells a relay.
pub(crate) enum ToRelay {
    /// The runner started the job's attempt R: the stream is asked for on SESSION.
    Started { session: Session, r: JobRef },
    /// A `stream-*` frame of the job's runner about its live attempt.
    Runner(Box<Frame>),
    /// The job ended, whatever its verdict.
    Ended,
    /// The link to the job's runner was lost.
    LinkLost,
}

struct Slot {
    to: mpsc::UnboundedSender<ToRelay>,
    /// Taken by the relay's task when it attaches.
    from: Option<mpsc::UnboundedReceiver<ToRelay>>,
    /// The runner of its started attempt.
    runner: Option<String>,
}

impl Slot {
    fn new() -> Slot {
        let (to, from) = mpsc::unbounded_channel();
        Slot {
            to,
            from: Some(from),
            runner: None,
        }
    }

    fn tell(&self, what: ToRelay) {
        // a relay that ended has dropped its end: the word is of no use
        drop(self.to.send(what));
    }
}

/// The queue's way to the relays of its debug jobs, by job. A slot is made by whichever comes first, the job's start or
/// its relay, so neither waits for the other and no word is lost between them.
#[derive(Default)]
pub(crate) struct Relays(Mutex<HashMap<String, Slot>>);

impl Relays {
    /// Job's attempt R started on RUNNER, reached over SESSION.
    pub(crate) fn started(&self, runner: &str, session: Session, r: &JobRef) {
        let mut slots = saman::lock(&self.0);
        let slot = slots.entry(r.job.clone()).or_insert_with(Slot::new);
        slot.runner = Some(runner.into());
        slot.tell(ToRelay::Started {
            session,
            r: r.clone(),
        });
    }

    /// The runner's `stream-*` frame F about JOB.
    pub(crate) fn frame(&self, job: &str, f: Frame) {
        if let Some(slot) = saman::lock(&self.0).get(job) {
            slot.tell(ToRelay::Runner(Box::new(f)));
        }
    }

    /// JOB ended: its relay hears it, and the slot goes.
    pub(crate) fn ended(&self, job: &str) {
        if let Some(slot) = saman::lock(&self.0).remove(job) {
            slot.tell(ToRelay::Ended);
        }
    }

    /// The link to RUNNER was lost.
    pub(crate) fn link_lost(&self, runner: &str) {
        for slot in saman::lock(&self.0).values() {
            if slot.runner.as_deref() == Some(runner) {
                slot.tell(ToRelay::LinkLost);
            }
        }
    }

    /// The words for JOB's relay; none when it already has one.
    pub(crate) fn attach(&self, job: &str) -> Option<mpsc::UnboundedReceiver<ToRelay>> {
        saman::lock(&self.0)
            .entry(job.into())
            .or_insert_with(Slot::new)
            .from
            .take()
    }

    /// Whether JOB has a relay.
    pub(crate) fn attached(&self, job: &str) -> bool {
        saman::lock(&self.0)
            .get(job)
            .is_some_and(|s| s.from.is_none())
    }
}

/// Where a relay is.
impl super::queue::Queue {
    /// Stops each debug job that has no relay: a jobs service that started again holds no hub's socket.
    pub(crate) async fn stop_unserved_debug_jobs(&self, now: u64) {
        let jobs = match self.unended_jobs().await {
            Ok(jobs) => jobs,
            Err(e) => {
                tracing::warn!("runners: the debug jobs are not looked at: {}", e.message());
                return;
            }
        };
        for id in jobs {
            let debug =
                matches!(self.job(&id).await, Ok(Some(j)) if j.spec.derived.debug.is_some());
            if debug
                && !self.debug.attached(&id)
                && let Err(e) = self.stop(&id, "the jobs service started again", now).await
            {
                tracing::warn!("runners: debug job {id} is not stopped: {}", e.message());
            }
        }
    }
}

/// Where a relay is.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum State {
    /// The job has not started.
    Waiting,
    /// `stream-open` is sent for attempt R, and the runner has not answered.
    Asked(JobRef),
    /// Both ends are there.
    Up(JobRef),
    Ended(StreamEnd),
}

/// What happens to a relay.
#[derive(Debug)]
pub(crate) enum Input {
    Started(JobRef),
    Runner(Box<Frame>),
    /// Bytes of the hub's socket.
    Hub(Vec<u8>),
    /// The hub's socket ended.
    HubClosed,
    JobEnded,
    LinkLost,
}

/// What a relay does about it, in this order.
#[derive(Debug, PartialEq)]
pub(crate) enum Do {
    /// To the runner.
    Send(Box<Frame>),
    /// To the hub's socket.
    Write(Vec<u8>),
    /// Stop the job.
    Stop,
    /// Close the hub's socket: the relay is over.
    Close,
}

impl Do {
    fn send(f: Frame) -> Do {
        Do::Send(Box::new(f))
    }
}

/// A relay's state. [`Machine::step`] is its only writer.
pub(crate) struct Machine {
    state: State,
    /// Bytes sent to the runner, and how many of them it has credited.
    sent: u64,
    credited: u64,
    /// Bytes taken from the runner.
    taken: u64,
    /// The hub's bytes that came before the stream was up.
    held: VecDeque<u8>,
}

impl Machine {
    pub(crate) fn new() -> Machine {
        Machine {
            state: State::Waiting,
            sent: 0,
            credited: 0,
            taken: 0,
            held: VecDeque::new(),
        }
    }

    pub(crate) fn state(&self) -> &State {
        &self.state
    }

    /// How many bytes of the hub's socket may be read now.
    pub(crate) fn room(&self) -> usize {
        if matches!(self.state, State::Ended(_)) {
            return 0;
        }
        let out = self.sent.saturating_sub(self.credited) + self.held.len() as u64;
        usize::try_from(WINDOW.saturating_sub(out)).unwrap_or(usize::MAX)
    }

    pub(crate) fn step(&mut self, input: Input) -> Vec<Do> {
        if matches!(self.state, State::Ended(_)) {
            return vec![];
        }
        match input {
            Input::Started(r) => {
                if self.state != State::Waiting {
                    return vec![];
                }
                self.state = State::Asked(r.clone());
                vec![Do::send(Frame::StreamOpen { r })]
            }
            Input::Runner(f) => self.runner_said(*f),
            Input::Hub(bytes) => {
                if matches!(self.state, State::Up(_)) {
                    self.send_up(bytes)
                } else {
                    self.held.extend(bytes);
                    vec![]
                }
            }
            Input::HubClosed => {
                let mut out = vec![];
                if let State::Asked(r) | State::Up(r) = &self.state {
                    out.push(Do::send(Frame::StreamClose {
                        r: r.clone(),
                        why: StreamEnd::HubClosed,
                    }));
                }
                out.extend(self.end(StreamEnd::HubClosed, true));
                out
            }
            Input::JobEnded => self.end(StreamEnd::AttemptEnded, false),
            Input::LinkLost => self.end(
                StreamEnd::Io {
                    error: "the runner's link was lost".into(),
                },
                true,
            ),
        }
    }

    fn runner_said(&mut self, f: Frame) -> Vec<Do> {
        let (mine, up) = match &self.state {
            State::Asked(r) => (f.job() == Some(r), false),
            State::Up(r) => (f.job() == Some(r), true),
            _ => (false, false),
        };
        if !mine {
            return vec![];
        }
        match f {
            Frame::StreamOpen { r } if !up => {
                self.state = State::Up(r);
                let held: Vec<u8> = std::mem::take(&mut self.held).into();
                self.send_up(held)
            }
            Frame::StreamData { r, offset, bytes } if up => {
                if offset != self.taken {
                    let why = StreamEnd::Protocol {
                        what: format!("bytes at {offset}, and the next is {}", self.taken),
                    };
                    return self.refuse(r, why);
                }
                self.taken += bytes.len() as u64;
                let upto = self.taken;
                vec![Do::Write(bytes), Do::send(Frame::StreamCredit { r, upto })]
            }
            Frame::StreamCredit { upto, .. } if up => {
                self.credited = self.credited.max(upto.min(self.sent));
                vec![]
            }
            // the job of an adapter that ended ends by itself: a stop would call it cancelled
            Frame::StreamClose { why, .. } => {
                let stop = why != StreamEnd::AdapterEnded;
                self.end(why, stop)
            }
            Frame::StreamData { r, .. } => {
                let why = StreamEnd::Protocol {
                    what: "bytes before the stream was joined".into(),
                };
                self.refuse(r, why)
            }
            _ => vec![],
        }
    }

    fn send_up(&mut self, bytes: Vec<u8>) -> Vec<Do> {
        let State::Up(r) = &self.state else {
            return vec![];
        };
        let mut out = vec![];
        for chunk in bytes.chunks(MAX_CHUNK) {
            out.push(Do::send(Frame::StreamData {
                r: r.clone(),
                offset: self.sent,
                bytes: chunk.to_vec(),
            }));
            self.sent += chunk.len() as u64;
        }
        out
    }

    fn refuse(&mut self, r: JobRef, why: StreamEnd) -> Vec<Do> {
        let mut out = vec![Do::send(Frame::StreamClose {
            r,
            why: why.clone(),
        })];
        out.extend(self.end(why, true));
        out
    }

    fn end(&mut self, why: StreamEnd, stop: bool) -> Vec<Do> {
        self.state = State::Ended(why);
        self.held.clear();
        let mut out = vec![];
        if stop {
            out.push(Do::Stop);
        }
        out.push(Do::Close);
        out
    }
}

/// How a relay ended: its reason, and whether its job is to be stopped.
#[derive(Debug, PartialEq)]
pub(crate) struct Over {
    pub why: StreamEnd,
    pub stop: bool,
}

/// Carries one debug session over HUB, the socket the hub listens on, until it ends. WORDS is the queue's side.
pub(crate) async fn relay(
    hub: tokio::net::UnixStream,
    mut words: mpsc::UnboundedReceiver<ToRelay>,
) -> Over {
    let (mut from_hub, mut to_hub) = hub.into_split();
    let mut buf = vec![0u8; MAX_CHUNK];
    let mut machine = Machine::new();
    let mut session: Option<Session> = None;
    let mut stop = false;
    let mut hub_gone = false;
    loop {
        let room = machine.room().min(MAX_CHUNK);
        let input = if hub_gone {
            Input::HubClosed
        } else {
            tokio::select! {
                word = words.recv() => match word {
                    Some(ToRelay::Started { session: s, r }) => {
                        session = Some(s);
                        Input::Started(r)
                    }
                    Some(ToRelay::Runner(f)) => Input::Runner(f),
                    Some(ToRelay::LinkLost) => Input::LinkLost,
                    Some(ToRelay::Ended) | None => Input::JobEnded,
                },
                n = from_hub.read(&mut buf[..room]), if room > 0 => match n {
                    Ok(0) => Input::HubClosed,
                    Ok(n) => Input::Hub(buf[..n].to_vec()),
                    Err(e) => {
                        tracing::info!("runners: a debug session's socket: {e}");
                        Input::HubClosed
                    }
                },
            }
        };
        for act in machine.step(input) {
            match act {
                Do::Send(f) => {
                    // a link that ended is told by its own word (`LinkLost`)
                    if let Some(s) = &session {
                        s.send(*f);
                    }
                }
                Do::Write(bytes) => {
                    if let Err(e) = to_hub.write_all(&bytes).await {
                        tracing::info!("runners: a debug session's socket: {e}");
                        hub_gone = true;
                    }
                }
                Do::Stop => stop = true,
                Do::Close => {
                    let why = match machine.state() {
                        State::Ended(why) => why.clone(),
                        _ => StreamEnd::Unknown,
                    };
                    return Over { why, stop };
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
