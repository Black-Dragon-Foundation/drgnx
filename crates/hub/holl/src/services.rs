//! The services the hub runs as processes of their own (docs/develop/hub.md, "Services"): one supervisor task for each,
//! the route of a call into it, and the `services` store that says how each one is.
//!
//! - **State.** One [`saman::supervise`] machine for each service, written only by its task, which copies it into the
//!   table that a route and `services/list` read and publishes [`Delta::Services`] in the same step.
//! - **Start.** The process gets one end of a socket pair. It says `link/hello` (a service of another build is refused
//!   until the hub restarts), then answers the lines its hub sends first ([`Spec::feeds`]: the settings and what else it
//!   must hold at each change; then [`Spec::first`]); only then is it `Running` and gets calls.
//! - **End.** The end of its link ends the run: each call in flight is `unavailable` with `sent: true`, the process is
//!   waited for and killed when it does not end, and the supervisor starts it again after its backoff. One that ended
//!   too often is `down` until the user starts it again ([`Services::restart`]).

use crate::dispatch::Routed;
use crate::link::{Incoming, Link, LinkAnswer, NotSent};
use crate::service_child::Handler;
use kall::Outbox;
use leidangr::port;
use runstav::service::{
    CHANGE, GROUPS, HELLO, Hello, LinkCaller, LinkGroups, PREPARE_STOP, REGISTER, RESYNC, Register,
    Service, ServiceState,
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

pub use runstav::methods::services::{ServiceEntry, ServicesList, StartStep};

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
    /// What it declares.
    pub needs: Needs,
}

/// The variables each service's process gets by their prefix: the locale's.
const SERVICE_ENV_PREFIXES: &[&str] = &["LC_"];

/// The variables each service's process gets by name, with its folders' (`stig::DIR_VARS`): the search path, the
/// language, the scratch folder, the program's own folders and its log and watchdog. What else one needs, it declares
/// ([`Needs`]). A proxy does not cross as a variable: its URL can hold a password.
const SERVICE_ENV: &[&str] = &[
    "PATH",
    "LANG",
    "TMPDIR",
    "DRGNX_PROFILE",
    "DRGNX_CONFIG_DIR",
    "DRGNX_DATA_DIR",
    "DRGNX_RATATOSKR_LOG",
    "DRGNX_RATATOSKR_STALL_MS",
    "DRGNX_RATATOSKR_STALL_FILE",
];

fn service_env_names(needs: &Needs) -> Vec<&'static str> {
    [SERVICE_ENV, stig::DIR_VARS, needs.env].concat()
}

fn service_env_prefixes(needs: &Needs) -> Vec<&'static str> {
    [SERVICE_ENV_PREFIXES, needs.env_prefixes].concat()
}

/// What one service declares, beside what each one gets: the closed list of what its process is given. Each service
/// keeps its own beside its registration.
#[derive(Clone, Copy, Debug, Default)]
pub struct Needs {
    /// Variables of the hub's environment, by name.
    pub env: &'static [&'static str],
    /// Variables by their prefix, for a driver whose names are no fixed set; each says why.
    pub env_prefixes: &'static [&'static str],
    /// The settings it reads ([`hattr::View`]).
    pub settings: &'static [&'static str],
    /// Variables of the hub's environment that can hold a secret (a proxy URL can): they cross as typed secrets on the
    /// link, never in the process's environment.
    pub secrets: &'static [&'static str],
}

/// The feed of the secrets NAMES: those of the hub's environment that are set, as `link/secrets`. A secret never
/// crosses in the environment of a service's process.
pub fn secrets_feed(names: &'static [&'static str]) -> (&'static str, Feed) {
    // the hub's environment does not change while it runs
    let moved = watch::channel(0).1;
    let data = Arc::new(move || {
        let set = names
            .iter()
            .filter_map(|name| stig::var(name).map(|value| ((*name).to_string(), value.into())));
        Value::Object(set.collect())
    });
    (runstav::service::SECRETS, Feed { moved, data })
}

/// The process groups of each service's children, by the name that its rows have: the supervisor writes it, the hub's
/// one writer of the process rows reads it ([`crate::proc_record`]).
pub type Groups = watch::Sender<BTreeMap<&'static str, Vec<draugr::Record>>>;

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
                env: draugr::env::build(
                    &service_env_names(&self.needs),
                    &service_env_prefixes(&self.needs),
                    &[],
                ),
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
    /// What it is sent before all other lines and again at each change, in this order: each the method of its first
    /// line, which is the name of its event too. The settings are the first.
    pub feeds: Vec<(&'static str, Feed)>,
    /// Serves what the service asks or tells the hub.
    pub hub: Arc<dyn Handler>,
    /// Where the groups of this service's children go.
    pub groups: Groups,
    /// The lines after the settings that must be answered before `Running`, in their order.
    pub first: First,
}

/// Why the hub does not run a service's process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    AnotherBuild,
    /// A process that the last run started could not be ended.
    Groups,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::AnotherBuild => f.write_str(
                "it is of another build than the hub: it stays down until the hub restarts",
            ),
            Refusal::Groups => f.write_str(
                "a process of its last run could not be ended: it stays down until the hub restarts",
            ),
        }
    }
}

/// How long a service's process has to end after its link, before it is killed.
const END_WITHIN: Duration = Duration::from_secs(1);

/// How long a service has to answer `link/prepare-stop` before its link is ended.
pub const PREPARE_WITHIN: Duration = Duration::from_secs(5);

/// What a route and `services/list` read of one service: written by its task only.
struct Row {
    state: ChildState<Refusal>,
    /// The link of a running one.
    link: Option<Arc<Link>>,
    feeds: Vec<(&'static str, Feed)>,
    /// The hub's handler for this service, told of each call to it ([`Handler::opened`]).
    hub: Arc<dyn Handler>,
    /// The generation of each feed that the running one has.
    sent: Vec<u64>,
    /// The step of the start it is at, and since when.
    starting: Option<(StartStep, String)>,
    /// Counts the user's restarts.
    restart: watch::Sender<u64>,
    /// It did useful work ([`Services::progress`]), which its task has not told the supervisor yet: taken with the end
    /// of its run.
    progress: bool,
}

impl Row {
    /// Sends a running service each feed that is newer than the one it has, before what is queued after this.
    fn push_feeds(&mut self) {
        let Some(link) = &self.link else {
            return;
        };
        for ((method, feed), sent) in self.feeds.iter().zip(&mut self.sent) {
            let now = *feed.moved.borrow();
            if now != *sent && link.event(method, (feed.data)()) {
                *sent = now;
            }
        }
    }

    /// [`Services::route`] of this service.
    fn route(&mut self) -> (ServiceState, Option<Arc<Link>>) {
        self.push_feeds();
        let link = self.link.as_ref().filter(|l| !l.has_ended());
        match (wire_state(&self.state), link) {
            // its link has ended and its task has not said so yet
            (ServiceState::Running, None) => (ServiceState::Backoff, None),
            (state, link) => (state, link.cloned()),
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
    live: Arc<crate::live_jobs::LiveJobs>,
    /// Told at each change of a row, for [`Services::all_run`].
    #[cfg(feature = "test-hooks")]
    moved: watch::Sender<()>,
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
            live: crate::live_jobs::LiveJobs::new(),
            #[cfg(feature = "test-hooks")]
            moved: watch::channel(()).0,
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
                feeds: spec.feeds.clone(),
                hub: spec.hub.clone(),
                sent: Vec::new(),
                starting: None,
                restart: watch::channel(0).0,
                progress: false,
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
            .map(|(service, row)| {
                let starting = row
                    .starting
                    .as_ref()
                    .filter(|_| matches!(row.state, ChildState::Starting));
                ServiceEntry {
                    service: *service,
                    state: wire_state(&row.state),
                    pid: match row.state {
                        ChildState::Running { pid } => pid,
                        _ => None,
                    },
                    why: why(*service, &row.state),
                    step: starting.map(|(step, _)| *step),
                    since: starting.map(|(_, since)| since.clone()),
                }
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
        let hub = saman::lock(&self.rows).get(&service).map(|r| r.hub.clone());
        let told = caller.clone();
        let sent = link.call_held(method, params, caller, |id| {
            hub.zip(told)
                .and_then(|(hub, caller)| hub.opened(id, &caller))
        });
        // the calls that may wait long: each works on a machine
        let within = (service == Service::Runners
            && !matches!(
                method,
                "runners/add"
                    | "runners/check"
                    | "runners/upgrade"
                    | "runners/probe-host"
                    | "runners/remove"
            ))
        .then_some(crate::runners_port::CALL_WITHIN);
        match sent {
            Ok(answer) => {
                let services = self.clone();
                Box::pin(async move {
                    // the bound passes on as what it is: `unavailable`, sent, the outcome not known
                    let lost = || {
                        let (state, _) = services.route(service);
                        wire::Error::unavailable(service, state, true, None)
                    };
                    let whole = async {
                        let reply = answer.await.unwrap_or_else(|_| Err(lost()))?;
                        // an answer can overtake the event that it speaks of: it is given on once the set holds it
                        if service == Service::Runners && reply.generation > 0 {
                            services.live.reached(reply.generation).await;
                        }
                        Ok(reply)
                    };
                    match within {
                        Some(within) => match crate::clock::timeout(within, whole).await {
                            Ok(reply) => reply,
                            Err(_elapsed) => Err(lost()),
                        },
                        None => whole.await,
                    }
                })
            }
            // a running service refuses only for its calls in flight
            Err(NotSent::Full) => refused(ServiceState::Running),
            Err(NotSent::Ended) => refused(ServiceState::Backoff),
            Err(NotSent::TooLong) => {
                let error = wire::Error::new(
                    wire::ErrorCode::TooLarge,
                    "the call is over the line limit of a service's link",
                );
                Box::pin(async move { Err(error) })
            }
        }
    }

    /// The jobs service's live jobs and job ends, as this hub follows them.
    pub fn live(&self) -> Arc<crate::live_jobs::LiveJobs> {
        self.live.clone()
    }

    /// Ends SERVICE's link, and whether a call would still go out on it. Its row stays held between the two, so its task
    /// cannot take the link out of it: a caller sees this moment when the task has not read the end yet.
    #[cfg(all(test, feature = "test-hooks"))]
    pub(crate) fn takes_calls_after_end(&self, service: Service) -> bool {
        let mut rows = saman::lock(&self.rows);
        let row = rows.get_mut(&service).expect("the service has a row");
        row.link.as_ref().expect("the service runs").close();
        row.route().1.is_some()
    }

    /// Whether a call of SERVICE made now has a link to go out on.
    pub(crate) fn takes_calls(&self, service: Service) -> bool {
        self.route(service).1.is_some()
    }

    /// SERVICE's state as a caller reads it, and its link when a call may go there.
    fn route(&self, service: Service) -> (ServiceState, Option<Arc<Link>>) {
        let mut rows = saman::lock(&self.rows);
        rows.get_mut(&service)
            .map_or((ServiceState::Down, None), Row::route)
    }

    /// The client's connection CONN has ended: no service's link waits for its calls any more, and the jobs service ends
    /// what it followed.
    pub fn conn_ended(&self, conn: u64) {
        for (service, row) in saman::lock(&self.rows).iter() {
            let Some(link) = &row.link else {
                continue;
            };
            link.forget(conn);
            if *service == Service::Runners {
                let closed = serde_json::json!(port::ConnClosed { conn });
                // a link that has ended took what the connection followed with it
                link.event(port::hub_events::CONN_CLOSED, closed);
            }
        }
    }

    /// Starts SERVICE's process again, from any state; false when the hub keeps no such service.
    pub fn restart(&self, service: Service) -> bool {
        let rows = saman::lock(&self.rows);
        let Some(row) = rows.get(&service) else {
            return false;
        };
        row.restart.send_modify(|asked| *asked += 1);
        true
    }

    /// SERVICE's process did useful work since its last start: its handled ends are counted from none again. It counts
    /// before the end of the run that it is told in, so that end is the first of the new count.
    pub fn progress(&self, service: Service) {
        if let Some(row) = saman::lock(&self.rows).get_mut(&service) {
            row.progress = true;
        }
    }

    /// SERVICE's start is at STEP from now.
    fn step(&self, service: Service, step: StartStep) {
        let now = crate::clock::wall()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        if let Some(row) = saman::lock(&self.rows).get_mut(&service) {
            row.starting = Some((step, stund::rfc3339(now)));
        }
        self.changed(service);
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
        #[cfg(feature = "test-hooks")]
        self.moved.send_replace(());
    }

    /// Waits until the process of each service runs (the test hook `__test_services_run`). Under the sequencer the events
    /// of the store [`STORE`] are held, so a client cannot wait on them.
    #[cfg(feature = "test-hooks")]
    pub(crate) async fn all_run(&self) {
        let mut moved = self.moved.subscribe();
        let runs = |s: &ServiceEntry| s.state == ServiceState::Running;
        while !self.list().services.iter().all(runs) {
            if moved.changed().await.is_err() {
                return;
            }
        }
    }

    /// The one writer of a service's row: its state as CHILD has it, and its LINK while it runs.
    fn show(&self, service: Service, child: &Supervised<Refusal>, link: Option<Arc<Link>>) {
        let state = child.state();
        // a service that the supervisor gave up; at the hub's own end nothing is to be freed
        if service == Service::Runners && !*self.stopping.borrow() {
            self.live
                .service_down(matches!(state, ChildState::Down { .. }));
        }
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
        let asked = saman::lock(&self.rows)
            .get(&service)
            .map(|row| row.restart.subscribe());
        let Some(asked) = asked else {
            return;
        };
        let mut restarts = Restarts { asked, done: 0 };
        while !*stopping.borrow() {
            if restarts.take() {
                child.handle(Event::Revive);
                self.show(service, &child, None);
                continue;
            }
            match child.state() {
                ChildState::Starting => {
                    self.run(&spec, &mut child, &mut stopping, &mut restarts)
                        .await
                }
                ChildState::Backoff { until, .. } => {
                    tokio::select! {
                        // timer: deadline — a restart backoff ends at a set time; no event ends it
                        () = crate::clock::sleep_until(until) => {
                            child.handle(Event::BackoffOver);
                            self.show(service, &child, None);
                        }
                        () = restarts.wanted() => {}
                        () = stopped(&mut stopping) => break,
                    }
                }
                // nothing moves it but its user or the hub's end
                ChildState::Down { .. } => {
                    tokio::select! {
                        () = restarts.wanted() => {}
                        () = stopped(&mut stopping) => {}
                    }
                }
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
        restarts: &mut Restarts,
    ) {
        let service = spec.service;
        // a deadline and not a span, taken before the launch: it holds the launch too
        let hello_by = child.hello_within().map(|d| crate::clock::now() + d);
        self.step(service, StartStep::Hello);
        // the last run's processes are gone before the next one is launched
        if !end_groups(spec).await {
            child.handle(Event::Refused(Refusal::Groups));
            self.show(service, child, None);
            return;
        }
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
            service,
            link: link.clone(),
            registered: BTreeSet::new(),
            follower: None,
            sent: Vec::new(),
            hub: spec.hub.clone(),
            calls: Vec::new(),
            name: beat_name(service),
            groups: spec.groups.clone(),
        };
        let hello = tokio::select! {
            hello = self.hello(spec, &mut run, &mut incoming) => hello,
            // timer: peer-may-vanish — a process that hangs before its hello sends no event
            () = crate::clock::sleep_until(hello_by.unwrap_or_else(crate::clock::now)), if hello_by.is_some() => {
                Err(Start::Ended(Some(How::NoHello)))
            }
            () = stopped(stopping) => Err(Start::Ended(None)),
            () = restarts.wanted() => Err(Start::Ended(None)),
        };
        // no limit from here: a service that said hello opens its stores while these lines wait, however long that
        // takes; its own watchdog ends it when it stalls
        let outcome = match hello {
            Ok(()) => tokio::select! {
                outcome = self.first_lines(spec, &mut run, &mut incoming) => outcome,
                () = restarts.wanted() => Start::Ended(None),
                () = stopped(stopping) => Start::Ended(None),
            },
            Err(outcome) => outcome,
        };
        match outcome {
            Start::Ready => {
                child.hello(process.pid());
                let mut moved: Vec<_> = spec
                    .feeds
                    .iter()
                    .map(|(_, feed)| {
                        let mut moved = feed.moved.clone();
                        moved.mark_changed();
                        moved
                    })
                    .collect();
                if let Some(row) = saman::lock(&self.rows).get_mut(&service) {
                    row.sent = run.sent.clone();
                }
                self.show(service, child, Some(link.clone()));
                // after it is published: a reader of the gap asks the service at once
                if service == Service::Runners {
                    self.live.gap();
                }
                let asked = loop {
                    tokio::select! {
                        () = any_moved(&mut moved) => {
                            if let Some(row) = saman::lock(&self.rows).get_mut(&service) {
                                row.push_feeds();
                            }
                        }
                        message = incoming.recv() => match message {
                            Some(message) => self.take(&mut run, message),
                            None => break false,
                        },
                        () = stopped(stopping) => break true,
                        () = restarts.wanted() => break true,
                    }
                };
                if asked {
                    // no client's call reaches it from here
                    self.show(service, child, None);
                    self.prepare(&mut run, &mut incoming).await;
                }
            }
            Start::Refused(why) => {
                child.refuse(why);
            }
            Start::Ended(_) => {}
        }
        // what the service said before its answer to prepare is still queued when the answer is taken (link.rs), so what
        // is queued now holds it all; its requests are not taken: no link is left for their answers
        take_queued(&mut incoming, |message| {
            if matches!(message, Incoming::Event(_)) {
                self.take(&mut run, message);
            }
        });
        // no call goes on this link from here
        if let Some(row) = saman::lock(&self.rows).get_mut(&service) {
            row.link = None;
        }
        link.close();
        if service == Service::Runners {
            self.live.lost();
        }
        // once for each run with a link, after its last line and before the next process is launched
        let handled = spec.hub.ended();
        let how = process.end(END_WITHIN).await;
        // a group that outlives this is tried again before the next launch
        end_groups(spec).await;
        let progress = saman::lock(&self.rows)
            .get_mut(&service)
            .is_some_and(|row| std::mem::take(&mut row.progress));
        if progress {
            child.progress();
        }
        // an end that the user asked for counts for nothing
        if !*stopping.borrow() && !restarts.pending() {
            let how = match outcome {
                // it is down for good: its end changes nothing
                Start::Refused(_) => None,
                Start::Ended(Some(why)) => Some(why),
                Start::Ready | Start::Ended(None) => Some(how),
            };
            match how {
                Some(how) if handled => {
                    child.handled_end(how);
                }
                Some(how) => {
                    child.ended_as(how);
                }
                None => {}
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
        // before anything of this link is taken: the handler holds the link when the service's first call comes, and
        // the reset for a new process does not throw away what that process sends
        spec.hub.linked(run.link.clone());
        if spec.service == Service::Runners {
            self.live.linked();
        }
        self.step(spec.service, StartStep::FirstLines);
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
        let mut lines = Vec::new();
        for (method, feed) in &spec.feeds {
            // read before the data: a change that comes now is sent again once it runs
            run.sent.push(*feed.moved.borrow());
            lines.push(((*method).to_string(), (feed.data)()));
        }
        for (method, params) in lines.into_iter().chain((spec.first)()) {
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
    /// Asks the service to finish what it must before its link ends, serving what it says until it answers or
    /// [`PREPARE_WITHIN`] passes.
    async fn prepare(&self, run: &mut Run, incoming: &mut mpsc::Receiver<Incoming>) {
        let Ok(mut answer) = run.link.call(PREPARE_STOP, Value::Null, None) else {
            return;
        };
        let by = crate::clock::now() + PREPARE_WITHIN;
        loop {
            tokio::select! {
                _ = &mut answer => return,
                message = incoming.recv() => match message {
                    Some(message) => self.take(run, message),
                    None => return,
                },
                // timer: deadline — a service that hangs gives no event, and its hub must still stop it
                () = crate::clock::sleep_until(by) => {
                    tracing::warn!("a service did not prepare for its stop in time");
                    return;
                }
            }
        }
    }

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
                // called here, in the order of the lines: only its future runs in a task
                let call = run.hub.clone().call(r.method, r.params, r.caller);
                let link = run.link.clone();
                run.calls.retain(|task| !task.is_finished());
                run.calls.push(saman::spawn("service:into-hub", async move {
                    let reply = call.await;
                    link.answer(
                        r.id,
                        reply.map(|served| LinkAnswer {
                            id: r.id,
                            result: served.result,
                            ignored: served.ignored,
                            generation: served.generation,
                        }),
                    );
                }));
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
            Incoming::Event(e) if e.event == GROUPS => {
                match serde_json::from_value::<LinkGroups>(e.data) {
                    Ok(named) => {
                        let records = named
                            .groups
                            .into_iter()
                            .map(|g| draugr::Record {
                                pid: Some(g.pid),
                                start_time: Some(g.start_time),
                                pgid: Some(g.pid),
                                boot_id: Some(g.boot_id),
                            })
                            .collect();
                        run.groups.send_modify(|all| {
                            all.insert(run.name, records);
                        });
                    }
                    Err(error) => tracing::warn!("a service's groups do not read: {error}"),
                }
            }
            Incoming::Event(e) if run.service == Service::Runners && e.event == port::live::SET => {
                match serde_json::from_value(e.data) {
                    Ok(set) => self.live.set(set),
                    Err(e) => tracing::warn!("a live set that is none: {e}"),
                }
            }
            Incoming::Event(e)
                if run.service == Service::Runners && e.event == port::live::ENDED =>
            {
                match serde_json::from_value(e.data) {
                    Ok(done) => self.live.ended(done),
                    Err(e) => tracing::warn!("a job's end that is none: {e}"),
                }
            }
            Incoming::Event(e) => run.hub.event(&e.event, e.data),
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
    service: Service,
    link: Arc<Link>,
    /// The bus stores it owns.
    registered: BTreeSet<straumr::StoreId>,
    /// Sends it the changes of the stores it follows; dropped with the run.
    follower: Option<saman::Task<()>>,
    /// The generation of each feed sent before `Running`.
    sent: Vec<u64>,
    /// What serves the service's own calls.
    hub: Arc<dyn Handler>,
    /// Those in flight; they end with the run.
    calls: Vec<saman::Task<()>>,
    /// The name that its groups are recorded under, and where.
    name: &'static str,
    groups: Groups,
}

/// Gives TAKE each line that is queued now, and none that comes meanwhile: a service that sends without a pause must not
/// hold its hub.
fn take_queued<T>(queue: &mut mpsc::Receiver<T>, mut take: impl FnMut(T)) {
    for _ in 0..queue.len() {
        let Ok(message) = queue.try_recv() else {
            return;
        };
        take(message);
    }
}

/// Ends the process groups that the service's last run named, and forgets those that are gone: false when one lives on.
async fn end_groups(spec: &Spec) -> bool {
    let name = beat_name(spec.service);
    let named = spec.groups.borrow().get(name).cloned().unwrap_or_default();
    if named.is_empty() {
        return true;
    }
    let outcomes = draugr::reap(&named, &draugr::RealSignaller).await;
    let left: Vec<_> = named
        .into_iter()
        .zip(outcomes)
        .filter_map(|(record, outcome)| {
            matches!(outcome, draugr::ReapOutcome::Failed(_)).then_some(record)
        })
        .collect();
    let ended = left.is_empty();
    if !ended {
        tracing::warn!(
            service = name,
            ?left,
            "a service's processes could not be ended"
        );
    }
    spec.groups.send_modify(|all| {
        if ended {
            all.remove(name);
        } else {
            all.insert(name, left);
        }
    });
    ended
}

/// The user's restarts of one service, as its task sees them.
struct Restarts {
    asked: watch::Receiver<u64>,
    done: u64,
}

impl Restarts {
    /// One was asked and is not taken yet.
    fn pending(&self) -> bool {
        *self.asked.borrow() != self.done
    }

    /// [`Restarts::pending`], and it is taken now.
    fn take(&mut self) -> bool {
        let pending = self.pending();
        self.done = *self.asked.borrow();
        pending
    }

    /// Until one is asked.
    async fn wanted(&mut self) {
        let done = self.done;
        // the sender lives as long as the row does
        drop(self.asked.wait_for(|asked| *asked != done).await);
    }
}

/// Until a feed of MOVED moves. One whose source is gone is waited for no more.
async fn any_moved(moved: &mut Vec<watch::Receiver<u64>>) {
    loop {
        let ended = {
            let mut waits: Vec<_> = moved.iter_mut().map(|m| Box::pin(m.changed())).collect();
            std::future::poll_fn(|cx| {
                for (i, wait) in waits.iter_mut().enumerate() {
                    if let std::task::Poll::Ready(got) = wait.as_mut().poll(cx) {
                        return std::task::Poll::Ready(got.is_err().then_some(i));
                    }
                }
                std::task::Poll::Pending
            })
            .await
        };
        let Some(gone) = ended else {
            return;
        };
        drop(moved.remove(gone));
    }
}

/// The answer of a call that has nothing to give.
fn done(id: u64) -> LinkAnswer {
    LinkAnswer {
        id,
        result: Value::Bool(true),
        ignored: Vec::new(),
        generation: 0,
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

/// How the user starts the service NAME again.
fn restart_action(name: &str) -> String {
    format!("`ratatoskr services restart {name}`")
}

/// The notice of a down CHILD of the supervisor whose standard TEXT says it stays down until the hub restarts: a
/// service's names the action that starts it again.
pub(crate) fn down_notice(child: &str, text: &str) -> String {
    let text = match child.strip_prefix("service:") {
        Some(name) => text.replace("the hub restarts", &restart_action(name)),
        None => text.to_string(),
    };
    format!("{child}: {text}")
}

/// Why a service that does not run does not.
fn why(service: Service, state: &ChildState<Refusal>) -> Option<String> {
    let ended = |how: How| match how {
        How::OnPurpose => "it ended".to_string(),
        How::Died => "it crashed".to_string(),
        How::Exit(leidangr::runners::queue::FORCED_EXIT) if service == Service::Runners => {
            "its job store's writer was stuck, so it ended itself (its log names the call)"
                .to_string()
        }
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
                "it ended too often, and stays down until {}; the last time {}",
                restart_action(service.name()),
                ended(*how)
            ),
            DownReason::Handled { how, .. } => format!(
                "it ended again with no progress, and stays down until {}; the last time {}",
                restart_action(service.name()),
                ended(*how)
            ),
            DownReason::Stopped => "the hub ended it".to_string(),
            DownReason::Temporary => "it ran to its end".to_string(),
        }),
    }
}

#[cfg(all(test, feature = "test-hooks"))]
mod tests;
