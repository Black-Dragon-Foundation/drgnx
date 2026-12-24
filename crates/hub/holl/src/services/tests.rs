use super::*;
use crate::service_child::{Handler, Served, serve};
use runstav::service::{Hello, Register, SETTINGS};
use serde_json::json;
use std::sync::Mutex;
use std::time::Duration;
use straumr::{Cursor, Delivery, Delta, StoreId};
use tokio::sync::{Notify, mpsc, watch};

const BUILD: &str = "test-build";

/// What one started service was asked, and what it may do to its hub.
#[derive(Default)]
struct Probe {
    asked: Mutex<Vec<String>>,
    link: Mutex<Option<Arc<Link>>>,
    /// Lets the lines before `Running` be answered.
    let_first: Notify,
    hold_first: bool,
}

impl Handler for Probe {
    fn call(
        &self,
        method: String,
        params: Value,
        _: Option<LinkCaller>,
    ) -> Boxed<'_, Result<Served, wire::Error>> {
        saman::lock(&self.asked).push(method.clone());
        Box::pin(async move {
            match method.as_str() {
                SETTINGS if self.hold_first => self.let_first.notified().await,
                "probe/hold" => std::future::pending().await,
                _ => {}
            }
            Ok(Served {
                result: json!({"echo": params}),
                ignored: Vec::new(),
            })
        })
    }

    // a change of the settings is noted in the order of the lines, with the calls
    fn event(&self, event: &str, data: Value) {
        if event == SETTINGS {
            saman::lock(&self.asked).push(format!("{event} {}", data["generation"]));
        }
    }

    fn linked(&self, link: Arc<Link>) {
        *saman::lock(&self.link) = Some(link);
    }
}

impl Probe {
    fn link(&self) -> Arc<Link> {
        saman::lock(&self.link).clone().expect("a linked service")
    }
}

/// A service as a task of the test: ending it aborts the task.
struct InTask {
    task: Option<saman::Task<()>>,
}

impl Process for InTask {
    fn pid(&self) -> u32 {
        41
    }

    fn end(&mut self, _: Duration) -> Boxed<'_, How> {
        self.task = None;
        Box::pin(async { How::Signal(9) })
    }
}

/// Starts a service in a task for each launch, and tells the test of it.
struct Fake {
    build: &'static str,
    hello: bool,
    hold_first: bool,
    started: mpsc::UnboundedSender<(Arc<Probe>, tokio::sync::oneshot::Sender<()>)>,
}

impl Launch for Fake {
    fn launch(&self) -> Boxed<'_, std::io::Result<(UnixStream, Box<dyn Process>)>> {
        Box::pin(async move {
            let (hub, service) = UnixStream::pair()?;
            let probe = Arc::new(Probe {
                hold_first: self.hold_first,
                ..Probe::default()
            });
            let (end, ended) = tokio::sync::oneshot::channel::<()>();
            let (build, hello, handler) = (self.build.to_string(), self.hello, probe.clone());
            let ours = probe.clone();
            let task = saman::spawn("test:service", async move {
                let run = async {
                    if hello {
                        let hello = Hello {
                            build,
                            service: Service::Index,
                            follows: vec!["hub-store".into()],
                        };
                        drop(serve(service, hello, handler).await);
                    } else {
                        let _open = service;
                        std::future::pending::<()>().await;
                    }
                };
                // the test ends the service (its link with it) by sending, or by dropping the sender
                tokio::select! {
                    () = run => {}
                    _ = ended => {
                        if let Some(link) = saman::lock(&ours.link).take() {
                            link.close();
                        }
                    }
                }
            });
            saman::delivered(self.started.send((probe, end)), "test: a start");
            let process: Box<dyn Process> = Box::new(InTask { task: Some(task) });
            Ok((hub, process))
        })
    }
}

struct Rig {
    services: Arc<Services>,
    bus: straumr::Bus,
    tree: saman::tree::Tree,
    started: mpsc::UnboundedReceiver<(Arc<Probe>, tokio::sync::oneshot::Sender<()>)>,
    /// The generation of the settings; the data holds it.
    settings: watch::Sender<u64>,
}

fn rig(build: &'static str, hello: bool, hold_first: bool) -> Rig {
    let bus = straumr::Bus::new(straumr::Limits::default());
    bus.register(StoreId::from("hub-store"), "h1", 0);
    let services = Services::new(&bus, "run-1".into(), BUILD.into());
    let tree = saman::tree::Tree::strict("test-services", saman::tree::Mode::InOrder);
    let (tx, started) = mpsc::unbounded_channel();
    let (settings, moved) = watch::channel(1);
    let current = moved.clone();
    services.keep(
        &tree,
        Spec {
            service: Service::Index,
            policy: Policy::on_hello(
                saman::supervise::Restart::Permanent,
                Duration::from_secs(30),
            ),
            launch: Arc::new(Fake {
                build,
                hello,
                hold_first,
                started: tx,
            }),
            settings: Feed {
                moved,
                data: Arc::new(move || json!({"generation": *current.borrow()})),
            },
            first: Arc::new(Vec::new),
        },
    );
    Rig {
        services,
        bus,
        tree,
        started,
        settings,
    }
}

/// The most real time a test waits for what the tasks do by themselves: a red, never a hang.
const WITHIN: Duration = Duration::from_secs(10);

impl Rig {
    fn state(&self) -> ServiceState {
        self.services.list().services[0].state
    }

    /// Runs the tasks until DONE. The clock stands: a test that needs a timer moves it.
    async fn until(&self, what: &str, mut done: impl FnMut(&Rig) -> bool) {
        let waited = crate::clock::real_timeout(WITHIN, async {
            while !done(self) {
                tokio::task::yield_now().await;
            }
        })
        .await;
        assert!(waited.is_ok(), "never: {what}; {:?}", self.services.list());
    }

    async fn start(&mut self) -> (Arc<Probe>, tokio::sync::oneshot::Sender<()>) {
        let got = crate::clock::real_timeout(WITHIN, self.started.recv()).await;
        got.ok().flatten().expect("a service was started")
    }

    /// The next start of the service after an end: its backoff passes on the clock.
    async fn restarted(&mut self) -> (Arc<Probe>, tokio::sync::oneshot::Sender<()>) {
        self.until("backoff", |r| r.state() == ServiceState::Backoff)
            .await;
        crate::clock::advance(Duration::from_secs(5)).await;
        self.start().await
    }

    fn ask(&self, method: &str) -> Boxed<'static, Result<LinkAnswer, wire::Error>> {
        self.services
            .call(Service::Index, method, json!({"n": 1}), None)
    }

    async fn end(self) {
        self.services.stop().await;
        self.tree.stop(&saman::Cancel::new()).await;
    }
}

fn test(build: &'static str, hello: bool, hold_first: bool, body: impl AsyncFnOnce(&mut Rig)) {
    crate::clock::on_virtual(async {
        let mut r = rig(build, hello, hold_first);
        body(&mut r).await;
        r.end().await;
    });
}

/// F's value, when it comes with no timer: what is published or queued already.
async fn soon<F: Future>(what: &str, f: F) -> F::Output {
    let mut f = std::pin::pin!(f);
    for _ in 0..1000 {
        tokio::select! {
            biased;
            v = &mut f => return v,
            () = tokio::task::yield_now() => {}
        }
    }
    panic!("never: {what}")
}

fn data(e: &wire::Error) -> (Value, Value) {
    let d = e.data.as_deref().expect("data");
    (d["state"].clone(), d["sent"].clone())
}

// no call is routed before the lines that come first are answered; then it is, with its params
#[test]
fn a_service_runs_only_after_its_hello_and_the_lines_before_it() {
    test(BUILD, true, true, async |r| {
        let (probe, _end) = r.start().await;
        r.until("the settings are asked", |_| {
            saman::lock(&probe.asked).as_slice() == [SETTINGS]
        })
        .await;
        assert_eq!(r.state(), ServiceState::Starting);
        let e = r.ask("probe/echo").await.expect_err("not running");
        assert_eq!(e.code, wire::ErrorCode::Unavailable);
        assert_eq!(data(&e), (json!("starting"), json!(false)));
        probe.let_first.notify_one();
        r.until("running", |r| r.state() == ServiceState::Running)
            .await;
        assert_eq!(r.services.list().services[0].pid, Some(41));
        let got = r.ask("probe/echo").await.expect("answered");
        assert_eq!(got.result, json!({"echo": {"n": 1}}));
        assert_eq!(*saman::lock(&probe.asked), [SETTINGS, "probe/echo"]);
    });
}

// a change of the settings reaches a running service before the next call of it, and with no call too
#[test]
fn a_running_service_gets_a_change_of_the_settings_before_the_next_call() {
    test(BUILD, true, false, async |r| {
        let (probe, _end) = r.start().await;
        r.until("running", |r| r.state() == ServiceState::Running)
            .await;
        r.settings.send_replace(2);
        r.ask("probe/echo").await.expect("answered");
        let changed = format!("{SETTINGS} 2");
        assert_eq!(
            *saman::lock(&probe.asked),
            [SETTINGS, changed.as_str(), "probe/echo"]
        );
        r.settings.send_replace(3);
        let newest = format!("{SETTINGS} 3");
        r.until("the change with no call", |_| {
            saman::lock(&probe.asked).contains(&newest)
        })
        .await;
    });
}

#[test]
fn a_service_of_another_build_is_refused() {
    test("another-build", true, false, async |r| {
        let (probe, _end) = r.start().await;
        r.until("down", |r| r.state() == ServiceState::Down).await;
        let why = r.services.list().services[0]
            .why
            .clone()
            .unwrap_or_default();
        assert!(why.contains("another build"), "{why}");
        assert!(saman::lock(&probe.asked).is_empty());
        let e = r.ask("probe/echo").await.expect_err("down");
        assert_eq!(data(&e), (json!("down"), json!(false)));
        assert!(r.started.try_recv().is_err(), "not started again");
    });
}

// a call in flight at the end of the link is `sent: true`; the service is started again after its backoff
#[test]
fn an_ended_link_fails_the_calls_in_flight_as_sent_and_restarts() {
    test(BUILD, true, false, async |r| {
        let (probe, end) = r.start().await;
        r.until("running", |r| r.state() == ServiceState::Running)
            .await;
        let waiting = r.ask("probe/hold");
        r.until("asked", |_| saman::lock(&probe.asked).len() == 2)
            .await;
        drop(end);
        let e = waiting.await.expect_err("the link ended");
        assert_eq!(e.code, wire::ErrorCode::Unavailable);
        assert_eq!(e.data.as_deref().expect("data")["sent"], json!(true));
        let _second = r.restarted().await;
        r.until("running again", |r| r.state() == ServiceState::Running)
            .await;
    });
}

#[test]
fn a_service_with_no_hello_in_time_is_ended() {
    test(BUILD, false, false, async |r| {
        let _first = r.start().await;
        crate::clock::advance(Duration::from_secs(31)).await;
        r.until("backoff", |r| r.state() == ServiceState::Backoff)
            .await;
        let why = r.services.list().services[0]
            .why
            .clone()
            .unwrap_or_default();
        assert!(why.contains("hello"), "{why}");
    });
}

// the hello limit is for the hello: a service that opens a large store while its first lines wait is left to do it
#[test]
fn a_service_that_said_hello_is_not_ended_as_silent() {
    test(BUILD, true, true, async |r| {
        let (probe, _end) = r.start().await;
        r.until("the settings are asked", |_| {
            saman::lock(&probe.asked).as_slice() == [SETTINGS]
        })
        .await;
        crate::clock::advance(Duration::from_secs(31)).await;
        for _ in 0..1000 {
            tokio::task::yield_now().await;
        }
        assert_eq!(r.state(), ServiceState::Starting);
        probe.let_first.notify_one();
        r.until("running", |r| r.state() == ServiceState::Running)
            .await;
    });
}

// a service's process gets the variables by name that the hub's own ssh, podman and session bus calls need
#[test]
fn a_service_gets_the_environment_its_tools_need() {
    let named = [
        "PATH",
        "DBUS_SESSION_BUS_ADDRESS",
        "SSH_AUTH_SOCK",
        "USER",
        "LOGNAME",
        "LANG",
        "LC_ALL",
        "TMPDIR",
        "SHELL",
        "KRB5CCNAME",
        "https_proxy",
        "NO_PROXY",
        "DRGNX_RATATOSKR_STALL_MS",
    ];
    let source = named
        .iter()
        .chain(&["AWS_SECRET_ACCESS_KEY", "LD_PRELOAD"])
        .map(|name| (name.into(), "v".into()));
    let got: BTreeSet<std::ffi::OsString> =
        draugr::env::build_from(source, &service_env_names(), SERVICE_ENV_PREFIXES, &[])
            .into_iter()
            .map(|(name, _)| name)
            .collect();
    assert_eq!(got, named.iter().map(Into::into).collect());
}

// the service's store is on the hub's bus; a restarted service that published nothing still resyncs its subscribers
#[test]
fn a_restarted_service_that_published_nothing_resyncs_its_subscribers() {
    test(BUILD, true, false, async |r| {
        let (probe, end) = r.start().await;
        r.until("running", |r| r.state() == ServiceState::Running)
            .await;
        let store = StoreId::from("probe-store");
        let register = |probe: &Probe, instance: &str| {
            let params = Register {
                store: store.clone(),
                instance_id: instance.into(),
                version: 0,
            };
            probe
                .link()
                .call(
                    runstav::service::REGISTER,
                    serde_json::to_value(params).expect("plain data"),
                    None,
                )
                .expect("sent")
        };
        register(&probe, "a")
            .await
            .expect("answered")
            .expect("taken");
        let cursor = r.bus.head(&store).expect("registered");
        let mut follow = r.bus.subscribe([cursor]);
        drop(end);
        let (second, _end) = r.restarted().await;
        r.until("running again", |r| r.state() == ServiceState::Running)
            .await;
        register(&second, "b")
            .await
            .expect("answered")
            .expect("taken");
        let got = soon("a delivery", follow.next()).await;
        assert!(matches!(got, Delivery::Resync(_)), "{got:?}");
    });
}

// each change of a state is a change of the store `services` that names the service
#[test]
fn each_state_of_a_service_is_published() {
    test(BUILD, true, false, async |r| {
        let store = StoreId::from(STORE);
        let mut follow = r.bus.subscribe([Cursor {
            store: store.clone(),
            instance_id: "run-1".into(),
            version: 0,
        }]);
        let _service = r.start().await;
        r.until("running", |r| r.state() == ServiceState::Running)
            .await;
        let got = soon("a delivery", follow.next()).await;
        let Delivery::Change(c) = got else {
            panic!("no change: {got:?}");
        };
        assert_eq!(c.store, store);
        assert_eq!(
            c.delta,
            Delta::Services {
                names: ["index".to_string()].into()
            }
        );
        let list = r.services.list();
        assert!(list.cursor.expect("a cursor").version >= 1);
    });
}

// the stop ends the service's process, and no call is routed after it
#[test]
fn stop_ends_each_service() {
    test(BUILD, true, false, async |r| {
        let (probe, _end) = r.start().await;
        r.until("running", |r| r.state() == ServiceState::Running)
            .await;
        let link = probe.link();
        r.services.stop().await;
        r.until("the service read the end", |_| !link.event("e", json!({})))
            .await;
        assert_eq!(r.state(), ServiceState::Down);
        let e = r.ask("probe/echo").await.expect_err("stopped");
        assert_eq!(data(&e), (json!("down"), json!(false)));
    });
}
