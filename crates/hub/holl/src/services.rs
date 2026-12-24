//! The services the hub runs as processes of their own (docs/develop/hub.md, "Services"): one supervisor task for each,
//! the route of a call into it, and the `services` store that says how each one is.
//!
//! - **State.** One [`saman::supervise`] machine for each service, written only by its task, which copies it into the
//!   table that a route and `services/list` read and publishes [`Delta::Services`] in the same step.
//! - **Start.** The process gets one end of a socket pair. It says `link/hello` (a service of another build is refused
//!   until the hub restarts), then answers the lines its hub sends first ([`Spec::first`]: the settings, then what else
//!   it must hold); only then is it `Running` and gets calls.
//! - **End.** The end of its link ends the run: each call in flight is `unavailable` with `sent: true`, the process is
//!   waited for and killed when it does not end, and the supervisor starts it again after its backoff.

use crate::dispatch::Routed;
use crate::link::{Incoming, Link, LinkAnswer, NotSent};
use kall::Outbox;
use runstav::service::{
    CHANGE, HELLO, Hello, LinkCaller, REGISTER, RESYNC, Register, SETTINGS, Service, ServiceState,
};
use runstav::wire;
use saman::supervise::{ChildState, DownReason, Event, How, Policy, Supervised};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use straumr::Delta;
use tokio::net::UnixStream;
use tokio::sync::{mpsc, watch};

pub use runstav::methods::services::{ServiceEntry, ServicesList};

/// The hub's bus store of the services' states.
pub const STORE: &str = "services";

/// A future of a trait method.
pub type Boxed<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A started service process.
pub trait Process: Send {
    fn pid(&self) -> u32;
    /// How it ended. When it has not ended `within`, it is killed first.
    fn end(&mut self, within: std::time::Duration) -> Boxed<'_, How>;
}

/// How a service's process is started: the hub's end of its link, and the process.
pub trait Launch: Send + Sync {
    fn launch(&self) -> Boxed<'_, std::io::Result<(UnixStream, Box<dyn Process>)>>;
}

/// A service as a process of this program: its end of the link is its descriptor 3.
pub struct Exe {
    pub program: std::path::PathBuf,
    pub args: Vec<std::ffi::OsString>,
}

/// The variables a service's process gets by their prefix: the program's own, and the locale's.
const SERVICE_ENV_PREFIXES: &[&str] = &["DRGNX_", "LC_"];

/// The variables a service's process gets by name, with PATH and its folders': what the programs that the hub's code
/// starts read (ssh: the agent's socket, its proxy and ticket; podman and the user's session: the bus, who the user is).
const SERVICE_ENV: &[&str] = &[
    "PATH",
    "DBUS_SESSION_BUS_ADDRESS",
    "SSH_AUTH_SOCK",
    "KRB5CCNAME",
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "TMPDIR",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
];

fn service_env_names() -> Vec<&'static str> {
    [SERVICE_ENV, stig::DIR_VARS].concat()
}

struct Child(draugr::Child);

impl Process for Child {
    fn pid(&self) -> u32 {
        self.0.id().unsigned_abs()
    }

    fn end(&mut self, within: Duration) -> Boxed<'_, How> {
        Box::pin(async move {
            use std::os::unix::process::ExitStatusExt;
            match self.0.wait_deadline(within).await {
                Ok(Some(status)) => match (status.code(), status.signal()) {
                    (Some(code), _) => How::Exit(code),
                    (None, Some(signal)) => How::Signal(signal),
                    (None, None) => How::Died,
                },
                Ok(None) => How::Died,
                Err(e) => {
                    tracing::warn!("a service's process: {e}");
                    How::LinkLost
                }
            }
        })
    }
}

impl Launch for Exe {
    fn launch(&self) -> Boxed<'_, std::io::Result<(UnixStream, Box<dyn Process>)>> {
        Box::pin(async move {
            let (ours, theirs) = std::os::unix::net::UnixStream::pair()?;
            let spec = draugr::Spec {
                program: self.program.clone(),
                args: self.args.clone(),
                env: draugr::env::build(&service_env_names(), SERVICE_ENV_PREFIXES, &[]),
                cwd: None,
                stdin_null: true,
                pass_fds: vec![draugr::spawn::PassFd {
                    fd: Arc::new(theirs.into()),
                    target: 3,
                }],
                new_session: false,
            };
            let opts = draugr::spawn::Opts {
                stdout: draugr::spawn::Redirect::Null,
                ..Default::default()
            };
            let child = draugr::spawn::spawn_with(spec, &opts).await?;
            ours.set_nonblocking(true)?;
            let process: Box<dyn Process> = Box::new(Child(child));
            Ok((UnixStream::from_std(ours)?, process))
        })
    }
}

/// The lines a service gets before it is `Running`, in order: each a method and its params.
pub type First = Arc<dyn Fn() -> Vec<(String, Value)> + Send + Sync>;

/// The settings as a service gets them: the first line, then each newer one.
#[derive(Clone)]
pub struct Feed {
    /// Moves with each change of what `data` gives.
    pub moved: watch::Receiver<u64>,
    pub data: Arc<dyn Fn() -> Value + Send + Sync>,
}

/// One service the hub keeps.
#[derive(Clone)]
pub struct Spec {
    pub service: Service,
    pub policy: Policy,
    pub launch: Arc<dyn Launch>,
    /// The settings, sent before all other lines and again at each change.
    pub settings: Feed,
    /// The lines after the settings that must be answered before `Running`, in their order.
    pub first: First,
}

/// Why the hub does not run a service's process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    AnotherBuild,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::AnotherBuild => f.write_str(
                "it is of another build than the hub: it stays down until the hub restarts",
            ),
        }
    }
}

/// How long a service's process has to end after its link, before it is killed.
const END_WITHIN: Duration = Duration::from_secs(1);

/// What a route and `services/list` read of one service: written by its task only.
struct Row {
    state: ChildState<Refusal>,
    /// The link of a running one.
    link: Option<Arc<Link>>,
    feed: Feed,
    /// The generation of the settings that the running one has.
    sent: u64,
}

impl Row {
    /// Sends a running service the settings that are newer than the ones it has, before what is queued after this.
    fn push_settings(&mut self) {
        let Some(link) = &self.link else {
            return;
        };
        let now = *self.feed.moved.borrow();
        if now != self.sent && link.event(SETTINGS, (self.feed.data)()) {
            self.sent = now;
        }
    }
}

/// The services, their states and their links.
pub struct Services {
    bus: straumr::Bus,
    store: straumr::Volatile,
    build: String,
    rows: Mutex<BTreeMap<Service, Row>>,
    stopping: watch::Sender<bool>,
    tasks: Mutex<Vec<saman::Task<()>>>,
}

impl Services {
    /// No service yet; their states are the store [`STORE`] of BUS, of INSTANCE. BUILD is this hub's build.
    pub fn new(bus: &straumr::Bus, instance: String, build: String) -> Arc<Services> {
        Arc::new(Services {
            bus: bus.clone(),
            store: straumr::Volatile::new(bus, STORE, instance),
            build,
            rows: Mutex::default(),
            stopping: watch::channel(false).0,
            tasks: Mutex::default(),
        })
    }

    /// Starts SPEC's service and keeps it, until TREE stops.
    pub fn keep(self: &Arc<Self>, tree: &saman::tree::Tree, spec: Spec) {
        let service = spec.service;
        saman::lock(&self.rows).insert(
            service,
            Row {
                state: ChildState::Starting,
                link: None,
                feed: spec.settings.clone(),
                sent: 0,
            },
        );
        self.changed(service);
        let task = saman::spawn(beat_name(service), self.clone().supervise(spec));
        saman::lock(&self.tasks).push(task);
        let services = self.clone();
        tree.add(
            saman::tree::Spec::new(beat_name(service), saman::tree::Kind::Task),
            move || {
                Box::pin(async move {
                    services.stop().await;
                    saman::tree::End::Stopped
                })
            },
        );
    }

    /// Sends the call R of a client's connection (CALLER, answered on OUT) to its service, in the order of these calls.
    /// The connection does not wait for the answer.
    pub fn forward(
        self: &Arc<Self>,
        r: Routed,
        caller: Option<LinkCaller>,
        conn: u64,
        out: &Arc<Outbox>,
    ) {
        let answer = self.call(r.service, r.method, r.params, caller);
        let Some(id) = r.id else {
            return;
        };
        let (out, method, mut ignored) = (out.clone(), r.method, r.ignored);
        saman::spawn("service:answer", async move {
            let result = match answer.await {
                Ok(answer) => {
                    ignored.extend(answer.ignored);
                    Ok(answer.result)
                }
                Err(e) => Err(e),
            };
            out.push(crate::front::answer_line_off(conn, Some(method), id, result, ignored).await);
        })
        .detach("ends with its call: an answer or the end of the service's link");
    }

    /// `services/list`: each service and its state.
    pub fn list(&self) -> ServicesList {
        // read before the rows: a client that follows the store from here misses no change
        let cursor = Some(self.store.cursor());
        let services = saman::lock(&self.rows)
            .iter()
            .map(|(service, row)| ServiceEntry {
                service: *service,
                state: wire_state(&row.state),
                pid: match row.state {
                    ChildState::Running { pid } => pid,
                    _ => None,
                },
                why: why(&row.state),
            })
            .collect();
        ServicesList { services, cursor }
    }

    /// Calls METHOD of SERVICE with PARAMS, made by CALLER. It is sent now, so calls cross in the order of these
    /// calls; the future gives the answer. A service that is not `Running` gives `unavailable` with `sent: false`; a link
    /// that ends with the call in flight gives it with `sent: true`.
    pub fn call(
        self: &Arc<Self>,
        service: Service,
        method: &str,
        params: Value,
        caller: Option<LinkCaller>,
    ) -> Boxed<'static, Result<LinkAnswer, wire::Error>> {
        let (state, link) = self.route(service);
        let refused = |state| {
            let error = wire::Error::unavailable(service, state, false, None);
            Box::pin(async move { Err(error) }) as Boxed<'static, _>
        };
        let Some(link) = link else {
            return refused(state);
        };
        match link.call(method, params, caller) {
            Ok(answer) => {
                let services = self.clone();
                Box::pin(async move {
                    match answer.await {
                        Ok(reply) => reply,
                        Err(_) => {
                            let (state, _) = services.route(service);
                            Err(wire::Error::unavailable(service, state, true, None))
                        }
                    }
                })
            }
            // a running service refuses only for its calls in flight
            Err(NotSent::Full) => refused(ServiceState::Running),
            Err(NotSent::Ended) => refused(ServiceState::Backoff),
        }
    }

    /// SERVICE's state as a caller reads it, and its link when a call may go there.
    fn route(&self, service: Service) -> (ServiceState, Option<Arc<Link>>) {
        let mut rows = saman::lock(&self.rows);
        let Some(row) = rows.get_mut(&service) else {
            return (ServiceState::Down, None);
        };
        row.push_settings();
        match (wire_state(&row.state), &row.link) {
            // its link has ended and its task has not said so yet
            (ServiceState::Running, None) => (ServiceState::Backoff, None),
            (state, link) => (state, link.clone()),
        }
    }

    /// The client's connection CONN has ended: no service's link waits for its calls any more.
    pub fn conn_ended(&self, conn: u64) {
        for row in saman::lock(&self.rows).values() {
            if let Some(link) = &row.link {
                link.forget(conn);
            }
        }
    }

    /// Ends every service: its link closes, and a process that does not end is killed.
    pub async fn stop(&self) {
        self.stopping.send_replace(true);
        let tasks = std::mem::take(&mut *saman::lock(&self.tasks));
        for task in tasks {
            if let Err(e) = task.await {
                tracing::warn!("a service's task: {}", e.message());
            }
        }
    }

    fn changed(&self, service: Service) {
        self.store.transition(Delta::Services {
            names: [service.name().to_string()].into(),
        });
    }

    /// The one writer of a service's row: its state as CHILD has it, and its LINK while it runs.
    fn show(&self, service: Service, child: &Supervised<Refusal>, link: Option<Arc<Link>>) {
        let state = child.state();
        let moved = {
            let mut rows = saman::lock(&self.rows);
            let Some(row) = rows.get_mut(&service) else {
                return;
            };
            let moved = row.state != state;
            row.state = state;
            row.link = link;
            moved
        };
        if moved {
            self.changed(service);
        }
    }

    /// The task of one service: it starts it, serves it, and starts it again as [`saman::supervise`] says.
    async fn supervise(self: Arc<Self>, spec: Spec) {
        let service = spec.service;
        let mut child = Supervised::<Refusal>::refusable(beat_name(service), spec.policy);
        let mut stopping = self.stopping.subscribe();
        while !*stopping.borrow() {
            match child.state() {
                ChildState::Starting => self.run(&spec, &mut child, &mut stopping).await,
                ChildState::Backoff { until, .. } => {
                    tokio::select! {
                        // timer: deadline — a restart backoff ends at a set time; no event ends it
                        () = crate::clock::sleep_until(until) => {
                            child.handle(Event::BackoffOver);
                            self.show(service, &child, None);
                        }
                        () = stopped(&mut stopping) => break,
                    }
                }
                // nothing moves it but the hub's end
                ChildState::Down { .. } => stopped(&mut stopping).await,
                // `run` leaves a child that ran in another state
                ChildState::Running { .. } => {
                    child.ended(false);
                }
            }
        }
        child.stop();
        self.show(service, &child, None);
    }

    /// One process of a service, from its start to its end; CHILD says how it ended. At the hub's stop it returns with
    /// the process ended and CHILD as it was.
    async fn run(
        &self,
        spec: &Spec,
        child: &mut Supervised<Refusal>,
        stopping: &mut watch::Receiver<bool>,
    ) {
        let service = spec.service;
        // a deadline and not a span, taken before the launch: it holds the launch too
        let hello_by = child.hello_within().map(|d| crate::clock::now() + d);
        let started = tokio::select! {
            started = spec.launch.launch() => started,
            () = stopped(stopping) => return,
        };
        let (stream, mut process) = match started {
            Ok(started) => started,
            Err(e) => {
                tracing::warn!(service = service.name(), "it did not start: {e}");
                child.ended_as(How::StartFailed(e.kind()));
                self.show(service, child, None);
                return;
            }
        };
        let (link, mut incoming) = Link::open(stream);
        let link = Arc::new(link);
        let mut run = Run {
            link: link.clone(),
            registered: BTreeSet::new(),
            follower: None,
            settings: 0,
        };
        let hello = tokio::select! {
            hello = self.hello(spec, &mut run, &mut incoming) => hello,
            // timer: peer-may-vanish — a process that hangs before its hello sends no event
            () = crate::clock::sleep_until(hello_by.unwrap_or_else(crate::clock::now)), if hello_by.is_some() => {
                Err(Start::Ended(Some(How::NoHello)))
            }
            () = stopped(stopping) => Err(Start::Ended(None)),
        };
        // no limit from here: a service that said hello opens its stores while these lines wait, however long that
        // takes; its own watchdog ends it when it stalls
        let outcome = match hello {
            Ok(()) => tokio::select! {
                outcome = self.first_lines(spec, &mut run, &mut incoming) => outcome,
                () = stopped(stopping) => Start::Ended(None),
            },
            Err(outcome) => outcome,
        };
        match outcome {
            Start::Ready => {
                child.hello(process.pid());
                let mut moved = spec.settings.moved.clone();
                moved.mark_changed();
                if let Some(row) = saman::lock(&self.rows).get_mut(&service) {
                    row.sent = run.settings;
                }
                self.show(service, child, Some(link.clone()));
                let mut settings_end = false;
                loop {
                    tokio::select! {
                        changed = moved.changed(), if !settings_end => match changed {
                            Ok(()) => {
                                if let Some(row) = saman::lock(&self.rows).get_mut(&service) {
                                    row.push_settings();
                                }
                            }
                            // no more changes come from a source that is gone
                            Err(_) => settings_end = true,
                        },
                        message = incoming.recv() => match message {
                            Some(message) => self.take(&mut run, message),
                            None => break,
                        },
                        () = stopped(stopping) => break,
                    }
                }
            }
            Start::Refused(why) => {
                child.refuse(why);
            }
            Start::Ended(_) => {}
        }
        // no call goes on this link from here
        if let Some(row) = saman::lock(&self.rows).get_mut(&service) {
            row.link = None;
        }
        link.close();
        let how = process.end(END_WITHIN).await;
        if !*stopping.borrow() {
            match outcome {
                // it is down for good: its end changes nothing
                Start::Refused(_) => {}
                Start::Ended(Some(why)) => {
                    child.ended_as(why);
                }
                Start::Ready | Start::Ended(None) => {
                    child.ended_as(how);
                }
            }
        }
        self.show(service, child, None);
    }

    /// The hello of the service's process, answered; else how its start ends.
    async fn hello(
        &self,
        spec: &Spec,
        run: &mut Run,
        incoming: &mut mpsc::Receiver<Incoming>,
    ) -> Result<(), Start> {
        let hello = loop {
            match incoming.recv().await {
                Some(Incoming::Request(r)) if r.method == HELLO => break r,
                Some(message) => self.take(run, message),
                None => return Err(Start::Ended(None)),
            }
        };
        let said = serde_json::from_value::<Hello>(hello.params)
            .ok()
            .filter(|h| h.build == self.build && h.service == spec.service);
        let Some(said) = said else {
            let error = wire::Error::new(wire::ErrorCode::Proto, Refusal::AnotherBuild.to_string());
            run.link.answer(hello.id, Err(error));
            return Err(Start::Refused(Refusal::AnotherBuild));
        };
        run.link.answer(hello.id, Ok(done(hello.id)));
        if !said.follows.is_empty() {
            let cursors = said
                .follows
                .iter()
                .map(|s| straumr::Cursor::start(s.as_str().into()));
            let subscription = self.bus.subscribe(cursors);
            run.follower = Some(saman::spawn(
                "service:follow",
                follow(subscription, run.link.clone()),
            ));
        }
        Ok(())
    }

    /// The lines that must be answered before `Running`, in their order.
    async fn first_lines(
        &self,
        spec: &Spec,
        run: &mut Run,
        incoming: &mut mpsc::Receiver<Incoming>,
    ) -> Start {
        // read before the data: a change that comes now is sent again once it runs
        run.settings = *spec.settings.moved.borrow();
        let settings = (SETTINGS.to_string(), (spec.settings.data)());
        for (method, params) in std::iter::once(settings).chain((spec.first)()) {
            let Ok(mut answer) = run.link.call(&method, params, None) else {
                return Start::Ended(None);
            };
            loop {
                tokio::select! {
                    reply = &mut answer => match reply {
                        Ok(Ok(_)) => break,
                        Ok(Err(e)) => {
                            tracing::warn!(service = spec.service.name(), "it refused {method}: {}", e.message);
                            return Start::Ended(Some(How::Died));
                        }
                        Err(_) => return Start::Ended(None),
                    },
                    message = incoming.recv() => match message {
                        Some(message) => self.take(run, message),
                        None => return Start::Ended(None),
                    },
                }
            }
        }
        Start::Ready
    }

    /// What a service asks or tells the hub.
    fn take(&self, run: &mut Run, message: Incoming) {
        match message {
            Incoming::Request(r) if r.method == REGISTER => {
                match serde_json::from_value::<Register>(r.params) {
                    Ok(said) => {
                        self.bus
                            .register(said.store.clone(), &said.instance_id, said.version);
                        run.registered.insert(said.store);
                        run.link.answer(r.id, Ok(done(r.id)));
                    }
                    Err(e) => {
                        let error = wire::Error::new(wire::ErrorCode::InvalidParams, e.to_string());
                        run.link.answer(r.id, Err(error));
                    }
                }
            }
            Incoming::Request(r) => {
                let error = wire::Error::new(
                    wire::ErrorCode::NoMethod,
                    format!("the hub takes no such call from a service: {}", r.method),
                );
                run.link.answer(r.id, Err(error));
            }
            Incoming::Event(e) if e.event == CHANGE => {
                match serde_json::from_value::<straumr::Change>(e.data) {
                    // a service publishes only the stores it registered
                    Ok(change) if run.registered.contains(&change.store) => {
                        self.bus.publish(change);
                    }
                    Ok(change) => {
                        tracing::warn!(store = %change.store.0, "a change of a store that is not the service's");
                    }
                    Err(e) => tracing::warn!("a service's change that is no change: {e}"),
                }
            }
            Incoming::Event(e) => tracing::debug!(event = e.event, "a service's event"),
        }
    }
}

/// How the start of a service's process went.
#[derive(Clone, Copy)]
enum Start {
    /// It said hello and took the lines before `Running`.
    Ready,
    Refused(Refusal),
    /// It did not get there; how, when the hub knows it better than the process's exit.
    Ended(Option<How>),
}

/// What one process of a service has with the hub.
struct Run {
    link: Arc<Link>,
    /// The bus stores it owns.
    registered: BTreeSet<straumr::StoreId>,
    /// Sends it the changes of the stores it follows; dropped with the run.
    follower: Option<saman::Task<()>>,
    /// The generation of the settings sent before `Running`.
    settings: u64,
}

/// The answer of a call that has nothing to give.
fn done(id: u64) -> LinkAnswer {
    LinkAnswer {
        id,
        result: Value::Bool(true),
        ignored: Vec::new(),
    }
}

/// SUBSCRIPTION's deliveries as events on LINK, until the link ends.
async fn follow(mut subscription: straumr::Subscription, link: Arc<Link>) {
    loop {
        let (event, data) = match subscription.next().await {
            straumr::Delivery::Change(change) => (CHANGE, serde_json::to_value(change)),
            straumr::Delivery::Resync(resync) => (RESYNC, serde_json::to_value(resync)),
        };
        let Ok(data) = data else {
            tracing::warn!(event, "a delivery that is not plain data");
            continue;
        };
        if !link.event(event, data) {
            return;
        }
    }
}

/// Until the hub stops its services.
async fn stopped(stopping: &mut watch::Receiver<bool>) {
    // the sender lives as long as the services do
    drop(stopping.wait_for(|stop| *stop).await);
}

/// SERVICE's name as a task, a beat and a child have it.
fn beat_name(service: Service) -> &'static str {
    match service {
        Service::Runners => "service:runners",
        Service::Index => "service:index",
        Service::Sessions => "service:sessions",
    }
}

fn wire_state(state: &ChildState<Refusal>) -> ServiceState {
    match state {
        ChildState::Starting => ServiceState::Starting,
        ChildState::Running { .. } => ServiceState::Running,
        ChildState::Backoff { .. } => ServiceState::Backoff,
        ChildState::Down { .. } => ServiceState::Down,
    }
}

/// Why a service that does not run does not.
fn why(state: &ChildState<Refusal>) -> Option<String> {
    let ended = |how: How| match how {
        How::OnPurpose => "it ended".to_string(),
        How::Died => "it crashed".to_string(),
        How::Exit(code) => format!("it exited with code {code}"),
        How::Signal(n) => format!("signal {n} ended it"),
        How::LinkLost => "its link to the hub ended and it did not".to_string(),
        How::NoHello => "no hello came from it in time".to_string(),
        How::StartFailed(kind) => format!("it did not start: {kind}"),
    };
    match state {
        ChildState::Starting | ChildState::Running { .. } => None,
        ChildState::Backoff { how, .. } => Some(ended(*how)),
        ChildState::Down { reason } => Some(match reason {
            DownReason::Refused(why) => why.to_string(),
            DownReason::Intensity { how, .. } => format!(
                "it ended too often, and stays down until the hub restarts; the last time {}",
                ended(*how)
            ),
            DownReason::Handled { how, .. } => format!(
                "it ended again with no progress, and stays down until the hub restarts; the last time {}",
                ended(*how)
            ),
            DownReason::Stopped => "the hub ended it".to_string(),
            DownReason::Temporary => "it ran to its end".to_string(),
        }),
    }
}

#[cfg(all(test, feature = "test-hooks"))]
mod tests;
