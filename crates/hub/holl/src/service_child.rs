//! The side of a service process (docs/develop/hub.md, "Services"): it says `link/hello` on the link its hub gave it,
//! answers the hub's calls until the link ends, and then ends. It answers nothing after the end.

use crate::link::{Incoming, Link, LinkAnswer};
use crate::services::Boxed;
use runstav::service::{
    GONE, GROUPS, HELLO, Hello, LinkCaller, LinkGroup, LinkGroups, PREPARE_STOP, SECRETS, Service,
};
use runstav::stores::{Numbers, Stores};
use runstav::wire;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use tokio::net::UnixStream;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::{mpsc, oneshot};

/// The hub's handler of a service that asks it nothing.
pub struct NoCalls;

impl Handler for NoCalls {
    fn call(
        self: Arc<Self>,
        method: String,
        _: Value,
        _: Option<LinkCaller>,
    ) -> Boxed<'static, Result<Served, wire::Error>> {
        Box::pin(async move {
            Err(wire::Error::new(
                wire::ErrorCode::NoMethod,
                format!("the hub takes no such call from a service: {method}"),
            ))
        })
    }
}

/// The secrets of a `link/secrets` line.
fn secrets(data: Value) -> Secrets {
    let Value::Object(named) = data else {
        return Secrets::new();
    };
    named
        .into_iter()
        .filter_map(|(name, value)| match value {
            Value::String(value) => Some((name, hulda::Secret::new(value))),
            _ => None,
        })
        .collect()
}

fn done(id: u64) -> LinkAnswer {
    LinkAnswer {
        id,
        result: Value::Bool(true),
        ignored: Vec::new(),
        generation: 0,
    }
}

/// Names the groups of the service's own children to the hub at each change, and before the answer that FLUSHES asks
/// for. One writer, so that an older list never crosses after a newer one.
async fn report_groups(link: Arc<Link>, mut flushes: mpsc::UnboundedReceiver<oneshot::Sender<()>>) {
    let mut changes = draugr::groups::subscribe();
    let mut sent = LinkGroups::default();
    loop {
        let flushed = tokio::select! {
            biased;
            flushed = flushes.recv() => match flushed {
                Some(flushed) => Some(flushed),
                None => return,
            },
            changed = changes.changed() => {
                if changed.is_err() {
                    return;
                }
                None
            }
        };
        // with no change since the last look, what was sent then is what is live
        if flushed.is_none() || changes.has_changed().unwrap_or(false) {
            changes.borrow_and_update();
            let groups =
                crate::clock::blocking(|b| draugr::groups::live_of(b, draugr::groups::Owner::Hub))
                    .await
                    .unwrap_or_default();
            let groups = LinkGroups {
                groups: groups
                    .into_iter()
                    .filter_map(|record| {
                        Some(LinkGroup {
                            pid: record.pid?,
                            start_time: record.start_time?,
                            boot_id: record.boot_id?,
                        })
                    })
                    .collect(),
            };
            if groups != sent
                && let Ok(data) = serde_json::to_value(&groups)
                && link.event(GROUPS, data)
            {
                sent = groups;
            }
        }
        if let Some(flushed) = flushed {
            saman::delivered(flushed.send(()), "a call's answer");
        }
    }
}

/// Says [`Handler::ended`] when the serving ends, however it ends.
struct Ended(Arc<dyn Handler>);

impl Drop for Ended {
    fn drop(&mut self) {
        self.0.ended();
    }
}

/// What a service answers a call with.
pub struct Served {
    pub result: Value,
    /// The params it did not take (`wire::Answer::ignored`).
    pub ignored: Vec<String>,
    /// [`runstav::service::LinkAnswer::generation`].
    pub generation: u64,
}

/// Secrets of the hub by their name; their `Debug` shows no value.
pub type Secrets = BTreeMap<String, hulda::Secret<String>>;

/// What a service does with what its hub sends.
pub trait Handler: Send + Sync + 'static {
    /// Serves the call METHOD with PARAMS, made by CALLER.
    fn call(
        self: Arc<Self>,
        method: String,
        params: Value,
        caller: Option<LinkCaller>,
    ) -> Boxed<'static, Result<Served, wire::Error>>;

    /// [`Handler::call`] of a request whose id on the link is ID: a call that the hub forwarded is named by it.
    fn forwarded(
        self: Arc<Self>,
        _id: u64,
        method: String,
        params: Value,
        caller: Option<LinkCaller>,
    ) -> Boxed<'static, Result<Served, wire::Error>> {
        self.call(method, params, caller)
    }

    /// The link has ended: before the calls in flight are dropped. In the hub, true says that the cause of this end is
    /// removed: the supervisor then counts it as a handled end. A service's side answers nobody.
    fn ended(&self) -> bool {
        false
    }

    /// An event of the hub.
    fn event(&self, _event: &str, _data: Value) {}

    /// The hub ends the link soon: what must reach it or the disk goes now. The hub waits for the answer, with a bound.
    fn prepare_stop(self: Arc<Self>) -> Boxed<'static, ()> {
        Box::pin(std::future::ready(()))
    }

    /// The secrets that the service declares, as the hub has them.
    fn secrets(&self, _secrets: Secrets) {}

    /// The link, once, before any call: for what the service tells the hub on its own.
    fn linked(&self, _link: Arc<Link>) {}

    /// This side sends the other the call ID, made by CALLER: what it gives is held until that call is over, so a call
    /// that comes back can name it ([`leidangr::port::Handle`]).
    fn opened(&self, _id: u64, _caller: &LinkCaller) -> crate::link::Held {
        None
    }
}

/// Serves HANDLER on STREAM as the service HELLO says, until the link ends. Each call runs on its own, and ends with the
/// link. An error: the hub refused the hello.
pub async fn serve(
    stream: UnixStream,
    hello: Hello,
    handler: Arc<dyn Handler>,
) -> villa::Result<()> {
    let (link, mut incoming) = Link::open(stream);
    let link = Arc::new(link);
    let params = serde_json::to_value(&hello).map_err(|e| villa::Error::internal(e.to_string()))?;
    let Ok(welcome) = link.call(HELLO, params, None) else {
        return Ok(());
    };
    match welcome.await {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => return Err(villa::Error::invalid(e.message)),
        // the hub ended before it answered
        Err(_) => return Ok(()),
    }
    handler.linked(link.clone());
    // dropped with this future: a call runs no longer than its link
    let mut running: BTreeMap<u64, saman::Task<()>> = BTreeMap::new();
    // declared after the calls, so dropped before them: the service takes back what it holds, then its calls drop
    let _ended = Ended(handler.clone());
    let (flush, flushes) = mpsc::unbounded_channel();
    let _groups = saman::spawn("service:groups", report_groups(link.clone(), flushes));
    while let Some(message) = incoming.recv().await {
        match message {
            Incoming::Request(request) if request.method == SECRETS => {
                handler.secrets(secrets(request.params));
                link.answer(request.id, Ok(done(request.id)));
            }
            #[cfg(feature = "test-hooks")]
            Incoming::Request(request) if request.method == test_clock::ADVANCE => {
                let link = link.clone();
                // no task of the clock: an advance waits for those
                let task = saman::spawn("service:advance", async move {
                    let reply = test_clock::advance(&request.params).await;
                    link.answer(
                        request.id,
                        reply.map(|result| LinkAnswer {
                            result,
                            ..done(request.id)
                        }),
                    );
                });
                running.insert(request.id, task);
            }
            Incoming::Request(request) => {
                let link = link.clone();
                running.retain(|_, task| !task.is_finished());
                let id = request.id;
                // called here, in the order of the lines: only its future runs in a task
                let call = if request.method == PREPARE_STOP {
                    let prepared = handler.clone().prepare_stop();
                    Box::pin(async move {
                        prepared.await;
                        Ok(Served {
                            result: Value::Bool(true),
                            ignored: Vec::new(),
                            generation: 0,
                        })
                    }) as Boxed<'static, _>
                } else {
                    handler
                        .clone()
                        .forwarded(id, request.method, request.params, request.caller)
                };
                let flush = flush.clone();
                let task = saman::spawn("service:call", async move {
                    let reply = call.await;
                    // no answer is sent before the children that its call started are named: the names are at the hub, taken or
                    // queued (link.rs), when the answer is
                    let (named, done) = oneshot::channel();
                    if flush.send(named).is_ok() && done.await.is_err() {
                        tracing::debug!("the link ends: the children are not named");
                    }
                    link.answer(
                        id,
                        reply.map(|served| LinkAnswer {
                            id,
                            result: served.result,
                            ignored: served.ignored,
                            generation: served.generation,
                        }),
                    );
                    // after the answer: what a large work freed goes back, and no caller waits for that
                    give_back_if_grown().await;
                });
                running.insert(id, task);
            }
            // the hub names the calls that nobody waits for and that only read
            Incoming::Event(event) if event.event == GONE => {
                for id in event.data["ids"].as_array().into_iter().flatten() {
                    if let Some(id) = id.as_u64() {
                        running.remove(&id);
                    }
                }
            }
            Incoming::Event(event) if event.event == SECRETS => {
                handler.secrets(secrets(event.data));
            }
            Incoming::Event(event) => handler.event(&event.event, event.data),
        }
    }
    Ok(())
}

/// The free pages go back when the call that ended left the process much larger ([`draugr::heap::trim_if_grown`]), off
/// the runtime's workers. The event is the end of a call: in a service of each call of the hub, and in the hub itself of
/// each call of a connection and of a tool.
pub(crate) async fn give_back_if_grown() {
    match crate::clock::blocking(draugr::heap::trim_if_grown).await {
        Ok(Err(e)) if e.kind() != villa::Kind::Unavailable => {
            tracing::warn!("the memory of this process: {}", e.message());
        }
        Ok(_) => {}
        Err(e) => tracing::warn!("the memory of this process: the trim did not run: {e}"),
    }
}
/// A service's `oom_score_adj`.
const OOM_SCORE: i32 = 500;

/// The service's runtime has this many workers, as the hub's: the watchdog runs one canary on each.
const WORKERS: usize = 2;

/// `ratatoskr service NAME DIR SOCKET STORES`: serves the service NAME on the link its hub gave it as descriptor 3, until the
/// link ends or a SIGTERM or SIGINT. Its log and its stall records are in DIR; its control socket is beside SOCKET. It
/// has the hub's own watchdog and forced end, so one that stalls ends and the hub starts it again.
pub fn run(name: &str, dir: &Path, socket: &Path, stores: Numbers) -> villa::Result<()> {
    let service = serde_json::from_value::<Service>(Value::String(name.to_string()))
        .map_err(|_| villa::Error::invalid(format!("no service {name}")))?;
    let stream = std::os::unix::net::UnixStream::from(
        draugr::passed_fd(3)
            .map_err(|e| villa::Error::invalid(format!("no link to a hub: {e}")))?,
    );
    stream
        .set_nonblocking(true)
        .map_err(|e| villa::Error::io(e.to_string()))?;
    let hello = Hello {
        build: crate::version::build_id().to_string(),
        service,
        follows: follows(service),
    };
    let handler = handler(service, dir, stores)?;
    // the kernel ends a service before the hub, and leaves what the service starts as the hub's own children are
    saman::entry(|b| draugr::oom::raise(b, OOM_SCORE))
        .map_err(|e| villa::Error::io(e.to_string()))?;
    // before any task starts, as the hub's (`serve --test-clock`)
    #[cfg(feature = "test-hooks")]
    if stig::var(test_clock::VAR).as_deref() == Some(name) {
        crate::clock::install_virtual();
    }
    let runtime = saman::Executor::tuned(WORKERS, |_builder| {
        // the virtual clock's look at the workers: a parked worker holds no deferred wake
        #[cfg(feature = "test-hooks")]
        _builder
            .on_thread_park(crate::clock::worker_parks)
            .on_thread_unpark(crate::clock::worker_unparks);
    })?;
    // after the oom score, which writes a file of `/proc` that a hardened process may not write; after the runtime's workers
    // started, so that the stall judge has the kernel's files about them; and before the hello: the hub sends secrets only to
    // a service that said it. One that cannot be hardened gets none: it does not start
    crate::server::harden()?;
    let (dir, socket) = (dir.to_path_buf(), socket.to_path_buf());
    runtime.block_on(async move {
        let at = dir.clone();
        let _log = crate::clock::blocking(move |b| {
            runstav::paths::private_dir(b, &at)?;
            annall::daily::init(b, &at)
        })
        .await
        .map_err(|e| villa::Error::io(e.to_string()))?
        .map_err(|e| villa::Error::io(format!("the log of the service: {e}")))?;
        // off on the virtual clock, as the hub's
        #[cfg(feature = "test-hooks")]
        let on_test_clock = crate::clock::is_virtual();
        #[cfg(not(feature = "test-hooks"))]
        let on_test_clock = false;
        let threshold = crate::stall::threshold(
            stig::var("DRGNX_RATATOSKR_STALL_MS").as_deref(),
            on_test_clock,
        );
        let watchdog = threshold.map(|t| crate::stall::start(t, WORKERS, None));
        // the dump of this process, which its control socket is asked for; a service without it still serves
        let dumps = saman::Handle::current()
            .map_err(|e| villa::Error::internal(e.to_string()))
            .and_then(|runtime| {
                vaka::stacks::install(dir.clone(), runtime, crate::version::commit())
            });
        if let Err(e) = dumps {
            tracing::warn!("the service makes no dump of itself: {e}");
        }
        let stop = Arc::new(vaka::control::Stop::new());
        let published = vaka::control::Published::new(crate::version::commit());
        let _owners = owners(service, &published.memory);
        let asked = stop.clone();
        let control = crate::clock::blocking(move |b| {
            vaka::control::start(b, &socket, &dir, asked, published, true)
        })
        .await
        .map_err(|e| villa::Error::io(e.to_string()))??;
        control.ready();
        let failed = |e: std::io::Error| villa::Error::io(format!("no signal handler: {e}"));
        let mut term = signal(SignalKind::terminate()).map_err(failed)?;
        let mut int = signal(SignalKind::interrupt()).map_err(failed)?;
        let stream = UnixStream::from_std(stream).map_err(|e| villa::Error::io(e.to_string()))?;
        // the link ends with this future, so the hub reads the end
        let served = tokio::select! {
            served = serve(stream, hello, handler) => served,
            _ = term.recv() => {
                tracing::info!("SIGTERM: stopping");
                Ok(())
            }
            _ = int.recv() => {
                tracing::info!("SIGINT: stopping");
                Ok(())
            }
            _ = stop.stopped() => {
                tracing::info!("asked on the control socket: stopping");
                Ok(())
            }
        };
        if let Some(watchdog) = watchdog {
            watchdog.stop();
        }
        crate::clock::blocking(move |b| control.remove_socket(b))
            .await
            .map_err(|e| villa::Error::io(e.to_string()))?;
        served
    })
}

/// The names of SERVICE's own memory in its report (`drgnx debug memory`), while the list holds them (`sqlite` is the
/// control plane's own).
fn owners(service: Service, list: &draugr::heap::Owners) -> Vec<draugr::heap::Owner> {
    let owner = |name, bytes: fn() -> u64| list.owner(name, move || Some(bytes()));
    match service {
        Service::Index => vec![
            owner("search graph", hrafn::graph::kept_graph_bytes),
            owner("search overlays", muninn::search::overlay_bytes),
            owner("search signs", hrafn::kept_sign_bytes),
            owner("search snapshots", hrafn::kept_snapshot_bytes),
        ],
        Service::Runners => vec![
            owner(
                "artifact lists",
                leidangr::runners::job::artifact_list_bytes,
            ),
            owner(
                "artifact rows",
                leidangr::runners::artifact::store::artifact_row_bytes,
            ),
            owner("job queue", leidangr::runners::job::job_queue_bytes),
            owner("job records", leidangr::runners::job::job_record_bytes),
        ],
    }
}

/// The handler of SERVICE, whose log folder is DIR, for the stores in the folders that NUMBERS says. A test build runs the
/// probe in the place of the service that `DRGNX_TEST_PROBE` names.
fn handler(service: Service, dir: &Path, numbers: Numbers) -> villa::Result<Arc<dyn Handler>> {
    #[cfg(feature = "test-hooks")]
    if stig::var_os("DRGNX_TEST_PROBE").is_some() {
        return Ok(Arc::new(probe::Probe::default()));
    }
    match service {
        Service::Index => Ok(crate::front::index::linked::in_process(
            runstav::paths::Env::process(),
            numbers,
        )),
        Service::Runners => {
            let hub = crate::runners_service::hub_of(dir);
            let data = runstav::paths::data_dir(&runstav::paths::Env::process());
            let stores = Stores::at(data, hub, numbers);
            Ok(crate::runners_service::composed_at(dir, stores))
        }
    }
}

/// The stores of the hub's bus that SERVICE follows.
fn follows(service: Service) -> Vec<String> {
    let names = match service {
        Service::Index => muninn::search::needs::FOLLOWS,
        Service::Runners => &[],
    };
    names.iter().map(ToString::to_string).collect()
}

/// The virtual clock of a service's own process: a test moves it through the hub (`__test_advance {service, ms}`), beside
/// the hub's.
#[cfg(feature = "test-hooks")]
pub(crate) mod test_clock {
    use crate::clock;
    use runstav::wire;
    use serde_json::{Value, json};
    use std::time::Duration;

    /// The variable that names the service whose process runs on a virtual clock.
    pub(crate) const VAR: &str = "DRGNX_TEST_SERVICE_CLOCK";

    /// The hub's call that moves the clock by its `ms`. It is answered as `__test_advance` is.
    pub(crate) const ADVANCE: &str = "test/advance";

    pub(super) async fn advance(params: &Value) -> Result<Value, wire::Error> {
        if !clock::is_virtual() {
            return Err(wire::Error::new(
                wire::ErrorCode::NotAllowed,
                format!("the service runs on the real clock: {VAR} does not name it"),
            ));
        }
        // what the service does since its hub's last line is done first: this process has no barrier of its own
        let mut busy = clock::settle_barrier(&[]).await.busy;
        let ms = params["ms"].as_u64().unwrap_or(0);
        let a = clock::advance(Duration::from_millis(ms)).await;
        busy.extend(a.busy);
        Ok(json!({
            "now_ms": a.now_ms,
            "woken": a.woken,
            "origins": a.origins,
            "busy": busy,
            "unnamed": a.unnamed,
        }))
    }
}

/// The service of the tests (`DRGNX_TEST_PROBE`): `probe/echo` answers its params and its process id; `probe/hold`
/// and `runners/list` never answer, and `probe/dropped` says how many of them were given up.
#[cfg(feature = "test-hooks")]
mod probe {
    use super::{Boxed, Handler, LinkCaller, Served, Value, wire};
    use serde_json::json;
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    pub(super) struct Probe {
        dropped: AtomicUsize,
        /// Each settings data that reached it, as its bytes.
        settings: Mutex<String>,
        secrets: Mutex<super::Secrets>,
        /// Its children, kept so that they run on.
        children: Mutex<Vec<draugr::Child>>,
    }

    /// A child that lives until it is killed; a JOB's outlives its service.
    async fn child(job: bool) -> Result<(draugr::Child, u32), wire::Error> {
        let failed = |e: std::io::Error| wire::Error::new(wire::ErrorCode::Internal, e.to_string());
        let spec = draugr::Spec {
            program: "/bin/sleep".into(),
            args: vec!["600".into()],
            env: Vec::new(),
            cwd: None,
            stdin_null: true,
            pass_fds: Vec::new(),
            new_session: false,
        };
        let opts = draugr::Opts {
            owner: if job {
                draugr::groups::Owner::JobStore
            } else {
                draugr::groups::Owner::Hub
            },
            stdout: draugr::Redirect::Null,
            stderr: draugr::Redirect::Null,
            ..draugr::Opts::default()
        };
        let child = draugr::spawn_with(spec, &opts).await.map_err(failed)?;
        let pid = child.id().unsigned_abs();
        Ok((child, pid))
    }

    /// A call that is held: counted when the service gives it up.
    struct Held(Arc<Probe>);

    impl Drop for Held {
        fn drop(&mut self) {
            self.0.dropped.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl Handler for Probe {
        fn secrets(&self, secrets: super::Secrets) {
            saman::lock(&self.secrets).extend(secrets);
        }

        fn event(&self, event: &str, data: Value) {
            if event == runstav::service::SETTINGS {
                saman::lock(&self.settings).push_str(&data.to_string());
            }
        }

        fn call(
            self: Arc<Self>,
            method: String,
            params: Value,
            _: Option<LinkCaller>,
        ) -> Boxed<'static, Result<Served, wire::Error>> {
            let held = matches!(method.as_str(), "probe/hold" | "runners/list")
                .then(|| Held(self.clone()));
            Box::pin(async move {
                let result = match method.as_str() {
                    "probe/hold" | "runners/list" => {
                        let _held = held;
                        std::future::pending().await
                    }
                    runstav::service::SETTINGS => {
                        saman::lock(&self.settings).push_str(&params.to_string());
                        Value::Bool(true)
                    }
                    "probe/child" => {
                        let (started, pid) = child(params["job"] == true).await?;
                        saman::lock(&self.children).push(started);
                        json!(pid)
                    }
                    "probe/secrets" => json!(
                        saman::lock(&self.secrets)
                            .iter()
                            .map(|(name, value)| (name.clone(), value.expose().clone()))
                            .collect::<std::collections::BTreeMap<_, _>>()
                    ),
                    "probe/env" => json!(stig::var(params["name"].as_str().unwrap_or_default())),
                    "probe/settings" => json!(saman::lock(&self.settings).clone()),
                    "probe/echo" => json!({"echo": params, "pid": std::process::id()}),
                    "probe/dropped" => json!(self.dropped.load(Ordering::SeqCst)),
                    other => {
                        return Err(wire::Error::new(
                            wire::ErrorCode::NoMethod,
                            format!("the probe has no {other}"),
                        ));
                    }
                };
                Ok(Served {
                    result,
                    ignored: Vec::new(),
                    generation: 0,
                })
            })
        }
    }
}

#[cfg(all(test, feature = "test-hooks"))]
mod tests {
    use super::*;
    use runstav::registry::Class;
    use serde_json::json;
    use std::sync::Mutex;
    use std::time::Duration;

    /// The methods it was asked, and those it gave up.
    #[derive(Default)]
    struct Holds {
        asked: Mutex<Vec<String>>,
        dropped: Arc<Mutex<Vec<String>>>,
        /// What happened, in its order.
        log: Arc<Mutex<Vec<String>>>,
    }

    struct Held(String, Arc<Mutex<Vec<String>>>, Arc<Mutex<Vec<String>>>);

    impl Drop for Held {
        fn drop(&mut self) {
            saman::lock(&self.2).push(format!("dropped {}", self.0));
            saman::lock(&self.1).push(std::mem::take(&mut self.0));
        }
    }

    impl Handler for Holds {
        fn ended(&self) -> bool {
            self.note_end();
            false
        }

        fn call(
            self: Arc<Self>,
            method: String,
            _: Value,
            _: Option<LinkCaller>,
        ) -> Boxed<'static, Result<Served, wire::Error>> {
            saman::lock(&self.asked).push(method.clone());
            saman::lock(&self.log).push(format!("call {method}"));
            let held = Held(method.clone(), self.dropped.clone(), self.log.clone());
            Box::pin(async move {
                if method == "probe/ignores" {
                    return Ok(Served {
                        result: Value::Null,
                        ignored: vec!["extra".into()],
                        generation: 0,
                    });
                }
                let _held = held;
                std::future::pending().await
            })
        }
    }

    impl Holds {
        fn note_end(&self) {
            saman::lock(&self.log).push("ended".to_string());
        }
    }

    /// The hub's end of the link of a service that HANDLER serves, after its hello; the task is the service.
    async fn served(handler: Arc<Holds>) -> (Link, saman::Task<()>) {
        let (hub, service) = UnixStream::pair().expect("a socket pair");
        let (link, mut incoming) = Link::open(hub);
        let hello = Hello {
            build: "b".into(),
            service: Service::Index,
            follows: Vec::new(),
        };
        let task = saman::spawn("test:service", async move {
            drop(serve(service, hello, handler).await);
        });
        let Some(Incoming::Request(hello)) = incoming.recv().await else {
            panic!("no hello");
        };
        link.answer(
            hello.id,
            Ok(LinkAnswer {
                id: 0,
                result: json!(true),
                ignored: Vec::new(),
                generation: 0,
            }),
        );
        (link, task)
    }

    async fn until(what: &str, done: impl Fn() -> bool) {
        let waited = crate::clock::real_timeout(Duration::from_secs(10), async {
            while !done() {
                tokio::task::yield_now().await;
            }
        })
        .await;
        assert!(waited.is_ok(), "never: {what}");
    }

    fn caller(conn_id: u64) -> Option<LinkCaller> {
        Some(LinkCaller {
            class: Class::User,
            sid: None,
            job: None,
            conn_id,
        })
    }

    // what a service did not take from the params reaches the client
    #[test]
    fn a_service_says_which_params_it_did_not_take() {
        crate::clock::on_virtual(async {
            let (link, _service) = served(Arc::default()).await;
            let answer = link.call("probe/ignores", json!({}), None).expect("sent");
            let answer = crate::clock::real_timeout(Duration::from_secs(10), answer)
                .await
                .expect("in time")
                .expect("answered")
                .expect("a result");
            assert_eq!(answer.ignored, ["extra"]);
        });
    }

    // the calls of a client that went: the read one is given up, the write one runs on
    #[test]
    fn a_call_that_only_reads_ends_when_its_client_goes() {
        crate::clock::on_virtual(async {
            let holds = Arc::new(Holds::default());
            let (link, _service) = served(holds.clone()).await;
            let read = link
                .call("runners/list", json!({}), caller(7))
                .expect("sent");
            let write = link
                .call("runners/add", json!({}), caller(7))
                .expect("sent");
            let other = link
                .call("runners/list", json!({}), caller(8))
                .expect("sent");
            until("the calls are asked", || {
                saman::lock(&holds.asked).len() == 3
            })
            .await;
            link.forget(7);
            until("the read is given up", || {
                !saman::lock(&holds.dropped).is_empty()
            })
            .await;
            assert_eq!(*saman::lock(&holds.dropped), ["runners/list"]);
            for gone in [read, write] {
                let ended = crate::clock::real_timeout(Duration::from_secs(10), gone).await;
                assert!(matches!(ended, Ok(Err(_))), "it waits no longer");
            }
            drop(other);
        });
    }

    // the service takes what it holds back before the calls of its link are dropped
    #[test]
    fn a_service_is_told_of_the_end_of_its_link_before_its_calls_drop() {
        crate::clock::on_virtual(async {
            let holds = Arc::new(Holds::default());
            let (link, service) = served(holds.clone()).await;
            let waiting = link.call("probe/a", json!({}), None).expect("sent");
            until("asked", || !saman::lock(&holds.asked).is_empty()).await;
            link.close();
            crate::clock::real_timeout(Duration::from_secs(10), service)
                .await
                .expect("in time")
                .expect("the service ends");
            // a call that is aborted drops at the runtime's next turn
            until("dropped", || saman::lock(&holds.log).len() == 3).await;
            assert_eq!(
                *saman::lock(&holds.log),
                ["call probe/a", "ended", "dropped probe/a"]
            );
            assert!(waiting.await.is_err());
        });
    }
}
