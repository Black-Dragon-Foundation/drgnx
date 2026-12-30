//! The one owner of the state of a key: a task that takes each event, steps the state ([`super::state`]) and does the
//! actions. All that changes the world goes through [`Actor::acted`], and through the [`World`] of its caller: this
//! module starts no program of its own.

use super::state::{Action, Event, Facts, Phase, Reason, Refusal, Server, Settings, State};
use super::table::ServerAt;
use crate::client::{Client, Owner};
use crate::clock;
use crate::ready::Readiness;
use serde_json::{Value, json};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use styri::{Loop as _, Reason as _};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot, watch};

// fixed: protocol — how long `initialize` and `shutdown` may take before the server counts as broken
const HANDSHAKE: Duration = Duration::from_secs(60);

pub type Boxed<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What the caller of the service gives it: the facts that refuse a server, the settings and the process.
pub trait World: Send + Sync + 'static {
    /// What refuses the server of KEY now.
    fn refusal<'a>(&'a self, key: &'a ServerAt) -> Boxed<'a, Option<Refusal>>;
    /// The `servers.*` settings now.
    fn settings(&self) -> Settings;
    /// Starts the program of KEY, in its sandbox and under its limit.
    fn start<'a>(&'a self, key: &'a ServerAt) -> Boxed<'a, Result<Running, Refusal>>;
    /// The server's answer to `initialize`.
    fn initialized(&self, _key: &ServerAt, _result: &Value) {}
    /// What the server said by itself.
    fn notice(&self, _key: &ServerAt, _notice: crate::notices::Notice) {}
}

/// A server's process.
pub struct Running {
    pub reader: Box<dyn AsyncRead + Send + Unpin>,
    pub writer: Box<dyn AsyncWrite + Send + Unpin>,
    /// The ready rule, the settings and the limits of the connection.
    pub owner: Owner,
    /// The parameters of `initialize`.
    pub initialize: Value,
    pub control: Box<dyn Control>,
    /// What the process itself says. [`ProcessEvent::Exited`] is its last.
    pub events: mpsc::UnboundedReceiver<ProcessEvent>,
}

pub trait Control: Send + Sync {
    /// Ends the process and everything it started. A control that is dropped does the same.
    fn kill(&self);
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProcessEvent {
    /// Its memory went above the mark: the peak and the limit, in MiB.
    HighMark { peak: u64, limit: u64 },
    Exited {
        log: String,
        killed_for_memory: Option<(u64, u64)>,
    },
}

pub(super) enum Message {
    Event(Event),
    Question(oneshot::Sender<Phase>),
    /// The connection with the server, while there is one.
    Client(oneshot::Sender<Option<Arc<Client>>>),
    /// An event of run NUMBER of the process: one of an older run says nothing.
    Run(u64, Event),
    /// The process of run NUMBER is there.
    Control(u64, Box<dyn Control>),
    /// The handshake of run NUMBER is done.
    Connected(u64, Arc<Client>),
}

pub(super) struct Actor<W: World> {
    key: ServerAt,
    world: Arc<W>,
    state: State,
    run: u64,
    born: stund::Instant,
    control: Option<Box<dyn Control>>,
    /// The run was to be killed before its control came.
    kill_due: bool,
    client: Option<Arc<Client>>,
    me: mpsc::WeakUnboundedSender<Message>,
    phase: watch::Sender<Phase>,
}

impl<W: World> Actor<W> {
    /// Starts the owner of KEY: the queue of its messages and its phase, now and at each change.
    pub(super) fn spawn(
        key: ServerAt,
        world: Arc<W>,
    ) -> (mpsc::UnboundedSender<Message>, watch::Receiver<Phase>) {
        let (tx, mut inbox) = mpsc::unbounded_channel();
        let (phase, seen) = watch::channel(Phase::default());
        let mut actor = Actor {
            key,
            world,
            state: State::default(),
            run: 0,
            born: clock::now(),
            control: None,
            kill_due: false,
            client: None,
            me: tx.downgrade(),
            phase,
        };
        clock::spawn("servers:actor", async move {
            while let Some(message) = inbox.recv().await {
                actor.take(message).await;
            }
            // the table is gone: the hub ends, and the dropped control ends the process
        });
        (tx, seen)
    }

    async fn take(&mut self, message: Message) {
        match message {
            Message::Event(event) => self.step(event),
            Message::Question(answer) => {
                let refusal = self.world.refusal(&self.key).await;
                self.step(Event::Question(refusal));
                // a caller that went away wants no answer
                if answer.send(self.state.phase().clone()).is_err() {
                    tracing::debug!("{}: a question has no asker left", self.key.server);
                }
            }
            Message::Client(answer) => {
                // a caller that went away wants no answer
                if answer.send(self.client.clone()).is_err() {
                    tracing::debug!("{}: a connection has no asker left", self.key.server);
                }
            }
            Message::Run(run, event) if run == self.run => {
                if matches!(event, Event::Exited { .. } | Event::StartFailed(_)) {
                    self.control = None;
                    self.client = None;
                }
                self.step(event);
            }
            Message::Control(run, control) if run == self.run => {
                self.control = Some(control);
                if self.kill_due {
                    self.acted(Action::Kill, &Reason::Deadline);
                }
            }
            Message::Connected(run, client) if run == self.run => {
                // asked to end while it started
                if matches!(self.state.phase(), Phase::Stopping(_)) {
                    shut_down(client.clone());
                }
                self.client = Some(client);
            }
            Message::Run(..) | Message::Control(..) | Message::Connected(..) => {}
        }
    }

    fn step(&mut self, event: Event) {
        let facts = Facts {
            now_ms: u64::try_from(clock::now().duration_since(self.born).as_millis())
                .unwrap_or(u64::MAX),
        };
        let settings = self.world.settings();
        let (next, decisions) = Server::step(&self.state, &facts, &event, &(), &settings);
        self.state = next;
        for decision in decisions {
            let (action, reason) = decision.into_parts();
            self.acted(action, &reason);
        }
        self.phase.send_if_modified(|shown| {
            let changed = shown != self.state.phase();
            if changed {
                shown.clone_from(self.state.phase());
            }
            changed
        });
    }

    /// The one executor of the step's actions.
    fn acted(&mut self, action: Action, reason: &Reason) {
        tracing::debug!(
            "{} of {}: {action:?}: {}",
            self.key.server,
            self.key.root.display(),
            reason.words()
        );
        match action {
            Action::Start => {
                self.run += 1;
                self.control = None;
                self.kill_due = false;
                self.client = None;
                let (world, key, run, to) = (
                    self.world.clone(),
                    self.key.clone(),
                    self.run,
                    self.me.clone(),
                );
                clock::spawn("servers:run", follow(world, key, run, to));
            }
            Action::Stop => {
                if let Some(client) = &self.client {
                    shut_down(client.clone());
                }
            }
            Action::Kill => match &self.control {
                Some(control) => control.kill(),
                None => self.kill_due = true,
            },
            // nobody asked has no event: a one-shot timer, and an older one is ignored by its number
            Action::ArmIdle { number, after_ms } => {
                self.later(after_ms, Message::Event(Event::IdleFired(number)));
            }
            // a server that reads nothing never exits by itself: the one-shot deadline of the stop
            Action::ArmStopDeadline { after_ms } => {
                self.later(after_ms, Message::Run(self.run, Event::StopDeadline));
            }
        }
    }

    fn later(&self, after_ms: u64, message: Message) {
        let to = self.me.clone();
        clock::spawn("servers:deadline", async move {
            clock::sleep(Duration::from_millis(after_ms)).await;
            post(&to, message);
        });
    }
}

/// MESSAGE to the owner; false once the owner is gone.
fn post(to: &mpsc::WeakUnboundedSender<Message>, message: Message) -> bool {
    to.upgrade().is_some_and(|to| to.send(message).is_ok())
}

/// Asks the server to end, as the protocol does. A server that does not answer is killed at the stop's deadline.
fn shut_down(client: Arc<Client>) {
    clock::spawn("servers:shutdown", async move {
        if let Err(e) = client.request("shutdown", Value::Null, HANDSHAKE).await {
            tracing::debug!("a language server does not shut down: {e}");
        }
        if let Err(e) = client.notify("exit", Value::Null, HANDSHAKE).await {
            tracing::debug!("a language server takes no exit: {e}");
        }
    });
}

/// One run of a server: its start, its handshake, and then what it and its process say, to the end of the process.
async fn follow<W: World>(
    world: Arc<W>,
    key: ServerAt,
    run: u64,
    to: mpsc::WeakUnboundedSender<Message>,
) {
    let running = match world.start(&key).await {
        Ok(running) => running,
        Err(why) => {
            post(&to, Message::Run(run, Event::StartFailed(why)));
            return;
        }
    };
    let Running {
        reader,
        writer,
        owner,
        initialize,
        control,
        mut events,
    } = running;
    // the control goes to the owner; one that reaches no owner is dropped there, which ends the process
    if !post(&to, Message::Control(run, control)) {
        return;
    }
    let (client, mut notices) = Client::with(reader, writer, owner);
    let handshake = async {
        let result = client.request("initialize", initialize, HANDSHAKE).await?;
        world.initialized(&key, &result);
        client.notify("initialized", json!({}), HANDSHAKE).await
    };
    if let Err(e) = handshake.await {
        post(&to, Message::Run(run, Event::Failed(e.to_string())));
    } else {
        post(&to, Message::Connected(run, client.clone()));
    }
    let mut status = client.status();
    let mut told = None;
    let (mut listening, mut hearing) = (true, true);
    loop {
        let now = status.borrow_and_update().readiness.clone();
        if client.ended().is_none() && told.as_ref() != Some(&now) {
            let event = match &now {
                Readiness::Loading => Event::Loading(client.statuses().join(", ")),
                Readiness::Ready { .. } => Event::Ready,
                Readiness::Failed(value) => Event::Failed(value.to_string()),
            };
            post(&to, Message::Run(run, event));
            told = Some(now);
        }
        tokio::select! {
            changed = status.changed(), if listening => listening = changed.is_ok(),
            heard = notices.next(), if hearing => match heard {
                Some(crate::notices::Heard::Notice(notice)) => world.notice(&key, notice),
                // the next question asks the server again
                Some(crate::notices::Heard::DiagnosticsLost) => {}
                None => hearing = false,
            },
            event = events.recv() => match event {
                Some(ProcessEvent::HighMark { peak, limit }) => {
                    post(&to, Message::Run(run, Event::HighMark { peak, limit }));
                }
                Some(ProcessEvent::Exited { log, killed_for_memory }) => {
                    post(&to, Message::Run(run, Event::Exited { log, killed_for_memory }));
                    return;
                }
                None => {
                    let log = "the watch of the process is gone".to_string();
                    post(&to, Message::Run(run, Event::Exited { log, killed_for_memory: None }));
                    return;
                }
            },
        }
    }
}
