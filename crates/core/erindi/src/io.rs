//! The I/O task: the one owner and writer of the link's live state (the machine, the table of calls, the cursors, the
//! connection). The UI thread only sends it commands and reads the state it publishes; it never waits on anything here.
//!
//! The task waits on events only: a command, the socket (readable, or writable while something is queued), and the
//! earliest deadline of a call in the table. With no call in flight and the link `Ready`, it waits on nothing timed: an
//! idle connection makes no wakeup.

use crate::appears::Appears;
use crate::bus::{Follow, HeadMap};
use crate::conn::{self, Proven, Wire};
use crate::directed::{Act, Arrived, Channel, Directed, Input};
use crate::ensure;
use crate::redial::Machine;
use crate::route::{Done, Outcome, Route};
use crate::state::{CloseReason, DialFailure, State};
use crate::{Cmd, Opts, Request, Shared};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use stund::Instant;
use tokio::sync::{mpsc, oneshot, watch};

/// What a call in the table carries back to its caller.
pub(crate) enum Reply {
    Caller(oneshot::Sender<villa::Result<Value>>),
    /// The editor's own `bus/subscribe`: its answer is the cursors it sent, and nothing reads it.
    Subscribe,
    /// The editor's own `subscribe` on the connection numbered LINK: its answer moves the editor channel.
    Editor {
        link: u64,
    },
}

/// The methods a hub of another build still answers: the editor can ask what it is and ask it to restart.
const MISMATCH_OK: [&str; 3] = ["status", "ping", "restart"];

/// How a connected session ended.
enum Ended {
    Lost(DialFailure),
    Stopped,
}

/// The channels the I/O task owns the ends of.
pub(crate) struct Ends {
    /// The UI side's commands.
    pub rx: mpsc::UnboundedReceiver<Cmd>,
    /// The editor channel's requests, to the receiver of `Hub::take_directed`.
    pub directed: mpsc::Sender<Arrived>,
    /// The heads of the followed stores: the follow state's one store.
    pub heads: watch::Sender<HeadMap>,
}

pub(crate) struct Io {
    pub(crate) socket: PathBuf,
    pub(crate) opts: Opts,
    pub(crate) rx: mpsc::UnboundedReceiver<Cmd>,
    pub(crate) shared: Arc<Shared>,
    pub(crate) machine: Machine,
    route: Route<Reply>,
    follow: Follow,
    /// The editor channel's one state, and the number of the connection that it is about.
    channel: Channel,
    link: u64,
    directed: mpsc::Sender<Arrived>,
    /// The OS's word that the socket came: a wait for a hub ends at it.
    appears: Appears,
    /// `ratatoskr ensure` ran already (it runs once).
    ensured: bool,
    ensure_task: Option<saman::Task<()>>,
}

impl Io {
    pub(crate) fn new(
        socket: PathBuf,
        opts: Opts,
        ends: Ends,
        shared: Arc<Shared>,
        machine: Machine,
    ) -> Io {
        Io {
            appears: Appears::new(&socket),
            socket,
            opts,
            rx: ends.rx,
            shared,
            machine,
            route: Route::new(),
            follow: Follow::new(ends.heads),
            channel: Channel::Off,
            link: 0,
            directed: ends.directed,
            ensured: false,
            ensure_task: None,
        }
    }

    /// Runs until the link is closed.
    pub(crate) async fn run(mut self) {
        // the watch on the socket's nearest folder is set before the first dial
        self.appears.rearm().await;
        loop {
            match self.machine.state().clone() {
                State::Connecting { .. } => self.dial().await,
                State::Backoff { retry_at, .. } => self.backoff(retry_at).await,
                State::GaveUp { .. } => self.parked().await,
                State::Closed { .. } => {
                    self.fail_all();
                    return;
                }
                // only `dial` and `session` hold these, and they leave through `failed`
                State::Handshake { .. } | State::Ready { .. } | State::Mismatch { .. } => {
                    self.failed(DialFailure::Eof);
                }
            }
        }
    }

    fn publish(&self) {
        self.shared.state.send_replace(self.machine.state().clone());
    }

    fn due(deadline: std::time::Duration) -> Instant {
        Instant::now() + deadline
    }

    /// A command while there is no proven connection.
    fn offline(&mut self, c: Cmd) {
        match c {
            Cmd::Call(r) => {
                let ends = matches!(
                    self.machine.state(),
                    State::GaveUp { .. } | State::Closed { .. }
                );
                if ends {
                    self.shared.bytes.release(r.bytes);
                    saman::delivered(
                        r.reply.send(Err(villa::Error::unavailable(
                            "the hub link has ended: no hub answers",
                        ))),
                        "erindi: a call refused while the link is down",
                    );
                } else {
                    self.route.submit(
                        Reply::Caller(r.reply),
                        &r.method,
                        r.params,
                        Self::due(r.deadline),
                        r.bytes,
                    );
                }
            }
            Cmd::Follow { stores, tx } => {
                self.follow.add(&stores, tx);
            }
            Cmd::Heads { stores } => {
                self.follow.track(&stores);
            }
            Cmd::Retry => {
                self.machine.restart();
                self.publish();
            }
            Cmd::Stop(why) => self.stop(why),
        }
    }

    fn stop(&mut self, why: CloseReason) {
        self.shared.closed.store(true, Ordering::Release);
        self.machine.stop(why);
        self.publish();
        self.fail_all();
    }

    /// Every call in the table ends as lost (the link is over, or it gave up).
    fn fail_all(&mut self) {
        for d in self.route.drain() {
            self.resolve(d);
        }
    }

    fn resolve(&mut self, d: Done<Reply>) {
        self.shared.bytes.release(d.bytes);
        let result = match d.outcome {
            Outcome::Answer(v) => Ok(v),
            Outcome::Error {
                code,
                message,
                data,
            } => {
                let kind = villa::Kind::from_wire(&code).unwrap_or(villa::Kind::Internal);
                let error = villa::Error::new(kind, message).with_detail(code);
                Err(match data {
                    Some(data) => error.with_source(crate::HubData(data)),
                    None => error,
                })
            }
            Outcome::Timeout => Err(villa::Error::timeout("the hub did not answer in time")),
            Outcome::Refused => Err(villa::Error::refused(
                "the hub is another build than the editor: only status, ping and restart go",
            )),
            Outcome::Lost => Err(villa::Error::unavailable(
                "the hub connection ended before the answer",
            )),
        };
        match d.token {
            Reply::Caller(tx) => {
                saman::delivered(tx.send(result), "erindi: a call's answer");
            }
            Reply::Editor { link } => {
                let ok = match result {
                    Ok(v) => v == Value::Bool(true),
                    Err(e) => {
                        tracing::warn!("the hub did not take the editor's subscription: {e}");
                        false
                    }
                };
                self.channel.step(Input::Answer { link, ok });
            }
            Reply::Subscribe => {
                if let Err(e) = result {
                    tracing::warn!("the hub did not take the bus subscription: {e}");
                }
            }
        }
    }

    fn expire(&mut self) {
        for d in self.route.expire(Instant::now()) {
            self.resolve(d);
        }
    }

    /// FUT, while the commands that come meanwhile are taken (a stop ends the wait). None when the link was closed.
    async fn meanwhile<T>(&mut self, fut: impl std::future::Future<Output = T>) -> Option<T> {
        tokio::pin!(fut);
        loop {
            tokio::select! {
                out = &mut fut => return Some(out),
                cmd = self.rx.recv() => match cmd {
                    Some(c) => {
                        self.offline(c);
                        if matches!(self.machine.state(), State::Closed { .. }) {
                            return None;
                        }
                    }
                    None => {
                        self.stop(CloseReason::AppExit);
                        return None;
                    }
                },
            }
        }
    }

    /// One dial: the trust check and the cap, the socket, the handshake; then the session while it lasts.
    async fn dial(&mut self) {
        self.shared.dials.fetch_add(1, Ordering::Relaxed);
        let socket = self.socket.clone();
        let stuck = self.opts.stuck;
        let opened = async move {
            let path = socket.clone();
            let cap = match saman::spawn_blocking("erindi:cap", move |b| conn::read_cap(b, &path))
                .await
            {
                Ok(r) => r?,
                Err(_) => return Err(DialFailure::Eof),
            };
            let stream = conn::connect(&socket, stuck).await?;
            Ok((stream, cap))
        };
        let Some(opened) = self.meanwhile(opened).await else {
            return;
        };
        let (stream, cap) = match opened {
            Ok(x) => x,
            Err(f) => return self.failed(f),
        };
        self.machine.handshake();
        self.publish();
        let session = self.opts.session.clone();
        let proven = self
            .meanwhile(conn::handshake(stream, &cap, stuck, session.as_deref()))
            .await;
        match proven {
            None => {}
            Some(Err(f)) => self.failed(f),
            Some(Ok(p)) => match self.session(p).await {
                Ended::Lost(why) => {
                    self.channel.step(Input::Lost);
                    // the state says that the connection is gone before any caller learns that its call is lost
                    let lost = self.route.lost();
                    self.failed(why);
                    for d in lost {
                        self.resolve(d);
                    }
                }
                Ended::Stopped => {
                    self.channel.step(Input::Lost);
                }
            },
        }
    }

    /// A dial or a connection failed: the next state, and `ratatoskr ensure` once when there is no hub.
    fn failed(&mut self, why: DialFailure) {
        self.machine.failed(why, Instant::now());
        self.publish();
        if why == DialFailure::NoSocket
            && !self.ensured
            && let Some(bin) = self.opts.ensure.clone()
        {
            self.ensured = true;
            self.ensure_task = Some(saman::spawn_blocking("erindi:ensure", move |b| {
                ensure::run(b, bin);
            }));
        }
        if matches!(self.machine.state(), State::GaveUp { .. }) {
            self.fail_all();
        }
    }

    /// Waiting to dial again: commands and the deadlines of queued calls are served, and the dial comes at RETRY_AT.
    async fn backoff(&mut self, retry_at: Instant) {
        loop {
            let now = Instant::now();
            if now >= retry_at {
                self.machine.retry();
                self.publish();
                return;
            }
            let wake = self.route.next_due().map_or(retry_at, |d| d.min(retry_at));
            tokio::select! {
                cmd = self.rx.recv() => match cmd {
                    Some(c) => {
                        self.offline(c);
                        if !matches!(self.machine.state(), State::Backoff { .. }) {
                            return;
                        }
                    }
                    None => {
                        self.stop(CloseReason::AppExit);
                        return;
                    }
                },
                () = stund::sleep(wake.saturating_duration_since(now)) => self.expire(),
                () = self.appears.changed() => {
                    if self.socket_came().await {
                        self.machine.retry();
                        self.publish();
                        return;
                    }
                }
            }
        }
    }

    /// Gave up: nothing is dialled until `Hub::retry`, or until the socket comes.
    async fn parked(&mut self) {
        tokio::select! {
            cmd = self.rx.recv() => match cmd {
                Some(c) => self.offline(c),
                None => self.stop(CloseReason::AppExit),
            },
            () = self.appears.changed() => {
                if self.socket_came().await {
                    self.machine.restart();
                    self.publish();
                }
            }
        }
    }

    /// The folder changed: the watch moves to the nearest folder that exists, then the socket is looked for (an event
    /// of the folder's making may have come before the watch reached into it).
    async fn socket_came(&mut self) -> bool {
        self.appears.rearm().await;
        self.appears.here().await
    }

    /// Whether the connection takes subscriptions: it is proven and of this build.
    fn subscribed(&self) -> bool {
        self.machine.state().is_ready()
    }

    /// The subscription on the next send: every cursor as it stands, before any call that was queued.
    fn subscribe(&mut self) {
        if let Some(sub) = self.follow.subscription() {
            match serde_json::to_value(&sub) {
                Ok(params) => self.route.submit_first(
                    Reply::Subscribe,
                    "bus/subscribe",
                    params,
                    Self::due(self.opts.stuck),
                    0,
                ),
                Err(e) => tracing::warn!("the bus subscription could not be encoded: {e}"),
            }
        }
    }

    /// Writes what is queued in the table onto WIRE.
    fn pump(&mut self, wire: &mut Wire) {
        for (id, method, params) in self.route.send_all() {
            wire.queue(&json!({"id": id, "method": method, "params": params}));
        }
    }

    /// The proven connection, until it ends. The subscription goes first, then the calls queued meanwhile, in order.
    async fn session(&mut self, proven: Proven) -> Ended {
        let Proven { mut wire, hello } = proven;
        self.machine.ready(hello, self.opts.commit.as_deref());
        if self.machine.state().is_ready() {
            self.link += 1;
            self.shared.connection.store(self.link, Ordering::Release);
        }
        self.publish();
        if matches!(self.machine.state(), State::Mismatch { .. }) {
            // a hub of another build: no subscription, and only status, ping and restart go
            for d in self.route.refuse_waiting(|m| MISMATCH_OK.contains(&m)) {
                self.resolve(d);
            }
        } else {
            if let Act::Subscribe = self.channel.step(Input::Ready { link: self.link }) {
                // the editor's `subscribe` goes before the bus subscription's place: that one is put first after it
                self.route.submit_first(
                    Reply::Editor { link: self.link },
                    "subscribe",
                    json!({}),
                    Self::due(self.opts.stuck),
                    0,
                );
            }
            self.subscribe();
        }
        self.pump(&mut wire);
        loop {
            let now = Instant::now();
            let due = self.route.next_due();
            tokio::select! {
                cmd = self.rx.recv() => match cmd {
                    Some(Cmd::Call(Request { method, params, deadline, bytes, reply })) => {
                        if matches!(self.machine.state(), State::Mismatch { .. })
                            && !MISMATCH_OK.contains(&method.as_str())
                        {
                            self.shared.bytes.release(bytes);
                            saman::delivered(
                                reply.send(Err(villa::Error::refused(
                                    "the hub is another build than the editor: only status, ping and restart go",
                                ))),
                                "erindi: a call refused by a hub of another build",
                            );
                        } else {
                            self.route.submit(Reply::Caller(reply), &method, params, Self::due(deadline), bytes);
                            self.pump(&mut wire);
                        }
                    }
                    Some(Cmd::Follow { stores, tx }) => {
                        if self.follow.add(&stores, tx) && self.subscribed() {
                            self.subscribe();
                            self.pump(&mut wire);
                        }
                    }
                    Some(Cmd::Heads { stores }) => {
                        if self.follow.track(&stores) && self.subscribed() {
                            self.subscribe();
                            self.pump(&mut wire);
                        }
                    }
                    Some(Cmd::Retry) => {}
                    Some(Cmd::Stop(why)) => {
                        self.stop(why);
                        return Ended::Stopped;
                    }
                    None => {
                        self.stop(CloseReason::AppExit);
                        return Ended::Stopped;
                    }
                },
                r = wire.readable() => {
                    if r.is_err() {
                        return Ended::Lost(DialFailure::Eof);
                    }
                    let eof = match wire.try_fill() {
                        Ok(eof) => eof,
                        Err(_) => return Ended::Lost(DialFailure::Eof),
                    };
                    while let Some(v) = wire.next() {
                        self.message(&v);
                    }
                    if eof {
                        if let Some(v) = wire.last() {
                            self.message(&v);
                        }
                        return Ended::Lost(DialFailure::Eof);
                    }
                }
                w = wire.writable(), if wire.has_out() => {
                    if w.is_err() || wire.try_flush().is_err() {
                        return Ended::Lost(DialFailure::Eof);
                    }
                }
                () = stund::sleep(due.map_or(std::time::Duration::ZERO, |d| d.saturating_duration_since(now))), if due.is_some() => {
                    self.expire();
                }
            }
        }
    }

    /// One request of the editor feed: handed to the receiver in `On`, with the link it came on. A full queue drops it and
    /// counts it; the hub decides what a request that nobody answered means (pair writes end by their time to live).
    fn directed(&mut self, event: &str, data: &Value) {
        let Act::Deliver { link } = self.channel.step(Input::Push) else {
            tracing::debug!("the hub's {event} came outside the editor channel: dropped");
            return;
        };
        let arrived = Arrived {
            link,
            what: Directed::decode(event, data),
        };
        if self.directed.try_send(arrived).is_err() {
            self.shared.directed_dropped.fetch_add(1, Ordering::Relaxed);
            tracing::warn!("the editor channel is full or gone: the hub's {event} is dropped");
        }
    }

    /// One message of the hub: the answer to a call, or an event of the bus.
    fn message(&mut self, v: &Value) {
        if let Some(id) = v["id"].as_u64() {
            let outcome = match v.get("error") {
                Some(e) => Outcome::Error {
                    code: e["code"].as_str().unwrap_or("internal").to_owned(),
                    message: e["message"].as_str().unwrap_or_default().to_owned(),
                    data: e.get("data").cloned(),
                },
                None => Outcome::Answer(v["result"].clone()),
            };
            if let Some(d) = self.route.answer(id, outcome) {
                self.resolve(d);
            }
            return;
        }
        let delivery = match v["event"].as_str() {
            Some("bus/change") => serde_json::from_value(v["data"].clone())
                .map(straumr::Delivery::Change)
                .map_err(|e| e.to_string()),
            Some("bus/resync") => serde_json::from_value(v["data"].clone())
                .map(straumr::Delivery::Resync)
                .map_err(|e| e.to_string()),
            Some(other) => return self.directed(other, &v["data"]),
            None => return,
        };
        match delivery {
            Ok(d) => {
                self.follow.apply(d);
            }
            Err(e) => tracing::warn!("a bus delivery of the hub is not what the bus sends: {e}"),
        }
    }
}
