use super::*;
use crate::live_jobs::Told;
use crate::service_child::{Handler, Served, serve};
use leidangr::port;
use runstav::service::{Hello, Register, SETTINGS};
use serde_json::json;
use std::sync::Mutex;
use std::time::Duration;
use straumr::{Cursor, Delivery, Delta, StoreId};
use tokio::sync::{Notify, mpsc, watch};

const BUILD: &str = "test-build";
/// The method of a second feed.
const DENY: &str = "index/deny";
/// The end of a client's connection.
const CLOSED: &str = port::hub_events::CONN_CLOSED;

/// What the hub was asked and told by a service, and what happened to its runs, in the order it happened.
#[derive(Default)]
struct HubSide {
    log: Mutex<Vec<String>>,
    /// What `ended` answers: the cause of the end is removed.
    handled: std::sync::atomic::AtomicBool,
}

impl HubSide {
    fn note(&self, what: impl Into<String>) {
        saman::lock(&self.log).push(what.into());
    }

    fn log(&self) -> Vec<String> {
        saman::lock(&self.log).clone()
    }
}

impl Handler for HubSide {
    fn call(
        self: Arc<Self>,
        method: String,
        _: Value,
        _: Option<LinkCaller>,
    ) -> Boxed<'static, Result<Served, wire::Error>> {
        self.note(format!("call {method}"));
        Box::pin(async move {
            Ok(Served {
                result: json!(method),
                ignored: Vec::new(),
                generation: 0,
            })
        })
    }

    fn event(&self, event: &str, _: Value) {
        self.note(format!("event {event}"));
    }

    fn linked(&self, _: Arc<Link>) {
        self.note("linked");
    }

    fn ended(&self) -> bool {
        self.note("ended");
        self.handled.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// What one started service was asked, and what it may do to its hub.
#[derive(Default)]
struct Probe {
    asked: Mutex<Vec<String>>,
    link: Mutex<Option<Arc<Link>>>,
    /// Lets the lines before `Running` be answered.
    let_first: Notify,
    hold_first: bool,
    /// Before it answers the settings line, it asks the hub a thing and sends the whole set of its live jobs.
    live_first: bool,
    /// The answer to `link/prepare-stop` waits for `let_prepare`.
    hold_prepare: std::sync::atomic::AtomicBool,
    let_prepare: Notify,
}

impl Handler for Probe {
    fn call(
        self: Arc<Self>,
        method: String,
        params: Value,
        _: Option<LinkCaller>,
    ) -> Boxed<'static, Result<Served, wire::Error>> {
        saman::lock(&self.asked).push(method.clone());
        Box::pin(async move {
            if method == SETTINGS && self.live_first {
                let link = self.link();
                let asked = link.call("hub/asked", Value::Null, None).expect("sent");
                asked.await.expect("an answer").expect("the hub's answer");
                assert!(link.event(port::live::SET, live_set(1)), "the set was sent");
            }
            match method.as_str() {
                SETTINGS if self.hold_first => self.let_first.notified().await,
                "probe/hold" => std::future::pending().await,
                _ => {}
            }
            Ok(Served {
                result: json!({"echo": params}),
                ignored: Vec::new(),
                generation: 0,
            })
        })
    }

    // a change of the settings is noted in the order of the lines, with the calls
    fn event(&self, event: &str, data: Value) {
        if event == SETTINGS || event == DENY {
            saman::lock(&self.asked).push(format!("{event} {}", data["generation"]));
        }
        if event == CLOSED {
            saman::lock(&self.asked).push(format!("{event} {}", data["conn"]));
        }
    }

    fn prepare_stop(self: Arc<Self>) -> Boxed<'static, ()> {
        saman::lock(&self.asked).push("prepare-stop".into());
        Box::pin(async move {
            if self.hold_prepare.load(std::sync::atomic::Ordering::SeqCst) {
                self.let_prepare.notified().await;
            }
        })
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
    service: Service,
    live_first: bool,
    hub: Arc<HubSide>,
    started: mpsc::UnboundedSender<(Arc<Probe>, tokio::sync::oneshot::Sender<()>)>,
}

impl Launch for Fake {
    fn launch(&self) -> Boxed<'_, std::io::Result<(UnixStream, Box<dyn Process>)>> {
        Box::pin(async move {
            self.hub.note("launch");
            let (hub, service) = UnixStream::pair()?;
            let probe = Arc::new(Probe {
                hold_first: self.hold_first,
                live_first: self.live_first,
                ..Probe::default()
            });
            let (end, ended) = tokio::sync::oneshot::channel::<()>();
            let (build, hello, handler) = (self.build.to_string(), self.hello, probe.clone());
            let ours = probe.clone();
            let service_is = self.service;
            let task = saman::spawn("test:service", async move {
                let run = async {
                    if hello {
                        let hello = Hello {
                            build,
                            service: service_is,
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
    /// The generation of the second feed, when the service has one.
    deny: watch::Sender<u64>,
    hub: Arc<HubSide>,
    groups: Groups,
}

/// A feed whose data holds its generation.
fn feed() -> (watch::Sender<u64>, Feed) {
    let (send, moved) = watch::channel(1);
    let current = moved.clone();
    let data = Arc::new(move || json!({"generation": *current.borrow()}));
    (send, Feed { moved, data })
}

fn rig(build: &'static str, hello: bool, hold_first: bool) -> Rig {
    rig_fed(build, hello, hold_first, false)
}

/// [`rig`], with a second feed after the settings when DENIED.
fn rig_fed(build: &'static str, hello: bool, hold_first: bool, denied: bool) -> Rig {
    rig_of(Service::Index, build, hello, hold_first, denied, false)
}

/// The whole set of the live jobs at GENERATION: one job of the session `s1`.
fn live_set(generation: u64) -> Value {
    json!({"generation": generation, "whole": true, "sessions": [{
        "session": "s1",
        "jobs": [{"id": "1", "label": "one", "started": 1.0, "at": "here"}],
    }]})
}

fn rig_of(
    service: Service,
    build: &'static str,
    hello: bool,
    hold_first: bool,
    denied: bool,
    live_first: bool,
) -> Rig {
    let bus = straumr::Bus::new(straumr::Limits::default());
    bus.register(StoreId::from("hub-store"), "h1", 0);
    let services = Services::new(&bus, "run-1".into(), BUILD.into());
    let tree = saman::tree::Tree::strict("test-services", saman::tree::Mode::InOrder);
    let (tx, started) = mpsc::unbounded_channel();
    let (settings, settings_feed) = feed();
    let (deny, deny_feed) = feed();
    let mut feeds = vec![(SETTINGS, settings_feed)];
    if denied {
        feeds.push((DENY, deny_feed));
    }
    let hub = Arc::new(HubSide::default());
    let groups: Groups = watch::channel(Default::default()).0;
    services.keep(
        &tree,
        Spec {
            service,
            policy: Policy::on_hello(
                saman::supervise::Restart::Permanent,
                Duration::from_secs(30),
            ),
            launch: Arc::new(Fake {
                build,
                hello,
                hold_first,
                service,
                live_first,
                hub: hub.clone(),
                started: tx,
            }),
            feeds,
            hub: hub.clone(),
            groups: groups.clone(),
            first: Arc::new(Vec::new),
        },
    );
    Rig {
        services,
        bus,
        tree,
        started,
        settings,
        deny,
        hub,
        groups,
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

/// F's value, when it comes with no timer of the test's clock, which stands. The wait is for F itself, bounded as a
/// hang is: the links' work runs on other threads, so no count of this thread's turns waits for it.
async fn soon<F: Future>(what: &str, f: F) -> F::Output {
    let waited = crate::clock::real_timeout(WITHIN, f).await;
    waited.unwrap_or_else(|_| panic!("never: {what}"))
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
        // the start is told from inside the launch: the hub waits for the hello only when the launch has returned
        r.until("the hello timer is armed", |_| crate::clock::sleepers() > 0)
            .await;
        // the limit and no more: the backoff that follows it is 1 s, which one advance would pass too
        crate::clock::advance(Duration::from_secs(30)).await;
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
        probe.let_first.notify_one();
        r.until("running", |r| r.state() == ServiceState::Running)
            .await;
        // this process runs: one that was ended as silent would have been followed by another
        assert!(
            r.started.try_recv().is_err(),
            "ended as silent after its hello"
        );
    });
}

// each service gets the base variables, and beside them what it declares, by name or by a driver's prefix; no name of
// the program is open by its prefix, and a proxy, which can hold a password, does not cross as a variable
#[test]
fn a_service_gets_only_the_variables_it_declares() {
    let base = [
        "PATH",
        "LANG",
        "LC_ALL",
        "TMPDIR",
        "DRGNX_PROFILE",
        "DRGNX_CONFIG_DIR",
        "DRGNX_DATA_DIR",
        "DRGNX_RATATOSKR_LOG",
        "DRGNX_RATATOSKR_STALL_MS",
        "DRGNX_RATATOSKR_STALL_FILE",
    ];
    let other = [
        "USER",
        "LOGNAME",
        "SHELL",
        "SSH_AUTH_SOCK",
        "KRB5CCNAME",
        "DBUS_SESSION_BUS_ADDRESS",
        "CUDA_VISIBLE_DEVICES",
        "https_proxy",
        "HTTPS_PROXY",
        "DRGNX_SOME_TOKEN",
        "AWS_SECRET_ACCESS_KEY",
        "LD_PRELOAD",
    ];
    let got = |needs: Needs| -> BTreeSet<std::ffi::OsString> {
        let source = base
            .iter()
            .chain(&other)
            .map(|name| (name.into(), "v".into()));
        draugr::env::build_from(
            source,
            &service_env_names(&needs),
            &service_env_prefixes(&needs),
            &[],
        )
        .into_iter()
        .map(|(name, _)| name)
        .collect()
    };
    let want: BTreeSet<std::ffi::OsString> = base.iter().map(Into::into).collect();
    assert_eq!(got(Needs::default()), want);
    let mut want = want;
    want.insert("SSH_AUTH_SOCK".into());
    want.insert("CUDA_VISIBLE_DEVICES".into());
    let declared = Needs {
        env: &["SSH_AUTH_SOCK"],
        env_prefixes: &["CUDA_"],
        settings: &[],
        secrets: &[],
    };
    assert_eq!(got(declared), want);
}

// a `starting` service says which step it is at, and since when
#[test]
fn a_starting_service_says_its_step_and_since_when() {
    let step = |r: &Rig| {
        let entry = r.services.list().services.remove(0);
        (entry.state, entry.step, entry.since.is_some())
    };
    test(BUILD, false, false, async |r| {
        let _first = r.start().await;
        assert_eq!(
            step(r),
            (ServiceState::Starting, Some(StartStep::Hello), true)
        );
    });
    test(BUILD, true, true, async |r| {
        let (probe, _end) = r.start().await;
        r.until("the settings are asked", |_| {
            !saman::lock(&probe.asked).is_empty()
        })
        .await;
        assert_eq!(
            step(r),
            (ServiceState::Starting, Some(StartStep::FirstLines), true)
        );
        probe.let_first.notify_one();
        r.until("running", |r| r.state() == ServiceState::Running)
            .await;
        assert_eq!(step(r), (ServiceState::Running, None, false));
    });
}

#[test]
fn stop_ends_a_service_that_is_starting() {
    test(BUILD, true, true, async |r| {
        let (probe, _end) = r.start().await;
        r.until("the settings are asked", |_| {
            !saman::lock(&probe.asked).is_empty()
        })
        .await;
        let stopped = crate::clock::real_timeout(WITHIN, r.services.stop()).await;
        assert!(stopped.is_ok(), "the stop waits for the start");
        assert_eq!(r.state(), ServiceState::Down);
        let e = r.ask("probe/echo").await.expect_err("stopped");
        assert_eq!(data(&e), (json!("down"), json!(false)));
    });
}

#[test]
fn a_service_that_ends_while_it_starts_is_started_again() {
    test(BUILD, true, true, async |r| {
        let (probe, end) = r.start().await;
        r.until("the settings are asked", |_| {
            !saman::lock(&probe.asked).is_empty()
        })
        .await;
        drop(end);
        let (second, _end) = r.restarted().await;
        second.let_first.notify_one();
        r.until("running", |r| r.state() == ServiceState::Running)
            .await;
    });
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

// the hub's handler hears of each run: `linked` when it runs, then `ended` once, before the next process is launched
#[test]
fn the_hub_ends_a_run_once_after_its_last_line_and_before_the_next_start() {
    test(BUILD, true, false, async |r| {
        let (_probe, end) = r.start().await;
        r.until("running", |r| r.state() == ServiceState::Running)
            .await;
        drop(end);
        let _second = r.restarted().await;
        r.until("running again", |r| r.state() == ServiceState::Running)
            .await;
        assert_eq!(
            r.hub.log(),
            ["launch", "linked", "ended", "launch", "linked"]
        );
    });
}

// what a service asks the hub is the hub's handler's, called in the order of the lines
#[test]
fn a_service_s_calls_reach_the_hub_s_handler_in_the_order_of_their_lines() {
    test(BUILD, true, false, async |r| {
        let (probe, _end) = r.start().await;
        r.until("running", |r| r.state() == ServiceState::Running)
            .await;
        let link = probe.link();
        let answers: Vec<_> = ["hosts/one", "hosts/two", "hosts/three"]
            .into_iter()
            .map(|method| link.call(method, json!({}), None).expect("sent"))
            .collect();
        for (answer, method) in answers
            .into_iter()
            .zip(["hosts/one", "hosts/two", "hosts/three"])
        {
            let got = crate::clock::real_timeout(WITHIN, answer)
                .await
                .expect("in time")
                .expect("answered")
                .expect("a result");
            assert_eq!(got.result, json!(method));
        }
        assert_eq!(
            r.hub.log()[2..],
            ["call hosts/one", "call hosts/two", "call hosts/three"]
        );
    });
}

// a second feed is a line that is answered before `running`, after the settings; its change goes before the next call
#[test]
fn a_second_feed_comes_before_running_and_its_change_before_the_next_call() {
    crate::clock::on_virtual(async {
        let mut r = rig_fed(BUILD, true, false, true);
        let (probe, _end) = r.start().await;
        r.until("running", |r| r.state() == ServiceState::Running)
            .await;
        assert_eq!(*saman::lock(&probe.asked), [SETTINGS, DENY]);
        r.deny.send_replace(2);
        r.ask("probe/echo").await.expect("answered");
        let changed = format!("{DENY} 2");
        assert_eq!(
            *saman::lock(&probe.asked),
            [SETTINGS, DENY, changed.as_str(), "probe/echo"]
        );
        r.end().await;
    });
}

// what a service sends before its first lines are answered is for the link it sends it on: the hub holds the link by
// then, and a set of live jobs is not thrown away by the reset that comes with a new link
#[test]
fn what_a_service_sends_before_its_first_lines_are_answered_is_kept() {
    crate::clock::on_virtual(async {
        let mut r = rig_of(Service::Runners, BUILD, true, false, false, true);
        let (_probe, _end) = r.start().await;
        r.until("running", |r| r.state() == ServiceState::Running)
            .await;
        let log = r.hub.log();
        let at = |what: &str| log.iter().position(|l| l == what);
        assert!(
            at("linked").expect("linked") < at("call hub/asked").expect("asked"),
            "{log:?}"
        );
        let live = r.services.live();
        // the answer of the line can overtake the event: the set is taken after `running`, and never thrown away
        r.until("the set of this link is held", |_| !live.away())
            .await;
        assert!(live.has_jobs("s1"));
        assert!(!live.has_jobs("s2"));
        r.end().await;
    });
}

// a gap says "ask again": it goes out when the service takes calls, never while its first lines are held
#[test]
fn the_gap_of_a_new_link_is_told_when_the_service_takes_calls() {
    crate::clock::on_virtual(async {
        let mut r = rig_of(Service::Runners, BUILD, true, true, false, false);
        let mut ends = r.services.live().ends();
        let (probe, _end) = r.start().await;
        r.until("the settings are asked", |_| {
            saman::lock(&probe.asked).as_slice() == [SETTINGS]
        })
        .await;
        assert!(ends.try_recv().is_err(), "a gap before the service runs");
        // the order that a loaded machine gives: the service's answer comes after any count of the test's own turns,
        // for the link's work runs on the other threads
        let release = async {
            for _ in 0..2000 {
                tokio::task::yield_now().await;
            }
            probe.let_first.notify_one();
        };
        let (gap, ()) = tokio::join!(soon("a gap", ends.recv()), release);
        assert!(matches!(gap, Ok(Told::Gap)));
        r.services
            .call(Service::Runners, "probe/echo", Value::Null, None)
            .await
            .expect("a reader of the gap can call the service");
        r.end().await;
    });
}

// a `down` service has its exit: the user starts it again, and its ends count from 0
#[test]
fn the_user_starts_a_down_service_again_and_its_ends_count_from_zero() {
    test(BUILD, true, false, async |r| {
        let (mut _probe, mut end) = r.start().await;
        for _ in 0..saman::supervise::INTENSITY {
            r.until("running", |r| r.state() == ServiceState::Running)
                .await;
            drop(end);
            (_probe, end) = r.restarted().await;
        }
        r.until("running", |r| r.state() == ServiceState::Running)
            .await;
        drop(end);
        r.until("down", |r| r.state() == ServiceState::Down).await;
        let why = r.services.list().services[0]
            .why
            .clone()
            .unwrap_or_default();
        assert!(why.contains("ratatoskr services restart index"), "{why}");
        assert!(r.services.restart(Service::Index));
        let (_probe, end) = r.start().await;
        r.until("running", |r| r.state() == ServiceState::Running)
            .await;
        drop(end);
        r.until("backoff, not down", |r| r.state() == ServiceState::Backoff)
            .await;
    });
}

#[test]
fn the_user_restarts_a_running_service_and_a_starting_one() {
    test(BUILD, true, true, async |r| {
        let (first, _end) = r.start().await;
        r.until("the settings are asked", |_| {
            !saman::lock(&first.asked).is_empty()
        })
        .await;
        assert!(r.services.restart(Service::Index));
        let (second, _end) = r.start().await;
        second.let_first.notify_one();
        r.until("running", |r| r.state() == ServiceState::Running)
            .await;
        assert!(r.services.restart(Service::Index));
        let (third, _end) = r.start().await;
        third.let_first.notify_one();
        r.until("running again", |r| r.state() == ServiceState::Running)
            .await;
        assert!(!r.services.restart(Service::Runners), "the hub keeps none");
    });
}

// the notice of a service that is down names the user's action; another child's does not change
#[test]
fn the_notice_of_a_down_service_names_the_restart() {
    let text = "it stays down until the hub restarts";
    assert_eq!(
        down_notice("service:index", text),
        "service:index: it stays down until `ratatoskr services restart index`"
    );
    assert_eq!(down_notice("runners", text), format!("runners: {text}"));
}

/// Asks the hub to stop its services, in a task of its own, once PROBE is told to hold the answer to prepare.
fn stop_held(r: &Rig, probe: &Probe) -> saman::Task<()> {
    probe
        .hold_prepare
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let services = r.services.clone();
    saman::spawn("test:stop", async move { services.stop().await })
}

fn asked_to_prepare(probe: &Probe) -> bool {
    saman::lock(&probe.asked)
        .iter()
        .any(|a| a == "prepare-stop")
}

// before the link ends the hub asks the service to prepare, and the link stands until it answered
#[test]
fn the_hub_asks_a_service_to_prepare_before_it_ends_the_link() {
    test(BUILD, true, false, async |r| {
        let (probe, _end) = r.start().await;
        r.until("running", |r| r.state() == ServiceState::Running)
            .await;
        let stopping = stop_held(r, &probe);
        r.until("asked to prepare", |_| asked_to_prepare(&probe))
            .await;
        assert!(probe.link().event("e", json!({})), "the link stands");
        probe.let_prepare.notify_one();
        // the stop's work runs on the other workers, so no count of yields here waits for it
        crate::clock::real_timeout(WITHIN, stopping)
            .await
            .expect("in time")
            .expect("stopped");
        assert_eq!(r.state(), ServiceState::Down);
    });
}

#[test]
fn a_service_that_does_not_prepare_is_ended_after_the_bound() {
    test(BUILD, true, false, async |r| {
        let (probe, _end) = r.start().await;
        r.until("running", |r| r.state() == ServiceState::Running)
            .await;
        let stopping = stop_held(r, &probe);
        r.until("asked to prepare", |_| asked_to_prepare(&probe))
            .await;
        crate::clock::advance(PREPARE_WITHIN + Duration::from_secs(1)).await;
        crate::clock::real_timeout(WITHIN, stopping)
            .await
            .expect("in time")
            .expect("stopped");
        assert_eq!(r.state(), ServiceState::Down);
    });
}

// an answer goes to its caller before the events that were sent ahead of it are taken (link.rs): the hub takes them all
// before a run ends, so what a service says before its answer to prepare is not lost. With one take for each event, a
// hub that drops what is queued takes all of these by a chance of one in a million
#[test]
fn what_a_service_says_before_it_answers_prepare_is_taken_before_its_run_ends() {
    test(BUILD, true, false, async |r| {
        let (probe, _end) = r.start().await;
        r.until("running", |r| r.state() == ServiceState::Running)
            .await;
        let stopping = stop_held(r, &probe);
        r.until("asked to prepare", |_| asked_to_prepare(&probe))
            .await;
        // queued with no wait between them: they reach the hub in one piece, ahead of the answer
        for n in 0..20 {
            assert!(probe.link().event(&format!("e{n}"), json!({})));
        }
        probe.let_prepare.notify_one();
        // the answer crosses the socket, so the stop is not done in a count of yields
        crate::clock::real_timeout(WITHIN, stopping)
            .await
            .expect("in time")
            .expect("stopped");
        let taken: Vec<String> = r
            .hub
            .log()
            .into_iter()
            .filter(|l| l.starts_with("event ") || l == "ended")
            .collect();
        let said: Vec<String> = (0..20)
            .map(|n| format!("event e{n}"))
            .chain(["ended".to_string()])
            .collect();
        assert_eq!(taken, said);
    });
}

// the service names its groups, the hub records them under its name, and none is left when its run has ended
#[test]
fn the_groups_a_service_names_are_recorded_until_its_run_ends() {
    test(BUILD, true, false, async |r| {
        let (probe, end) = r.start().await;
        r.until("running", |r| r.state() == ServiceState::Running)
            .await;
        // no process has this pid or boot: nothing is signalled when its run ends
        let group = json!({"pid": 999_999_999, "start_time": 1, "boot_id": "none"});
        assert!(
            probe
                .link()
                .event(runstav::service::GROUPS, json!({"groups": [group]}))
        );
        let named = |r: &Rig| r.groups.borrow().get("service:index").map_or(0, Vec::len);
        r.until("recorded", |r| named(r) == 1).await;
        drop(end);
        let _second = r.restarted().await;
        assert_eq!(named(r), 0);
    });
}

// an end whose cause the handler removed is a handled end: the third in a row with no progress puts the service down,
// where three crashes would be tried once more
#[test]
fn three_handled_ends_with_no_progress_put_a_service_down() {
    test(BUILD, true, false, async |r| {
        r.hub
            .handled
            .store(true, std::sync::atomic::Ordering::SeqCst);
        for end in 1..=3 {
            let (_probe, stop) = if end == 1 {
                r.start().await
            } else {
                r.restarted().await
            };
            r.until("running", |r| r.state() == ServiceState::Running)
                .await;
            drop(stop);
        }
        r.until("down", |r| r.state() == ServiceState::Down).await;
    });
}

// progress starts that count again: two handled ends on each side of it leave the service to be started again. Four
// crashes would not
#[test]
fn progress_starts_the_count_of_handled_ends_again() {
    test(BUILD, true, false, async |r| {
        r.hub
            .handled
            .store(true, std::sync::atomic::Ordering::SeqCst);
        for end in 1..=4 {
            let (_probe, stop) = if end == 1 {
                r.start().await
            } else {
                r.restarted().await
            };
            r.until("running", |r| r.state() == ServiceState::Running)
                .await;
            if end == 3 {
                r.services.progress(Service::Index);
            }
            drop(stop);
        }
        r.until("ended four times", |r| {
            r.hub.log().iter().filter(|l| *l == "ended").count() == 4
                && r.state() != ServiceState::Running
        })
        .await;
        assert_eq!(r.state(), ServiceState::Backoff);
    });
}

// a service that sends without a pause must not hold the hub's stop: what is queued when the take begins is what is
// taken, and what comes during it is left
#[test]
fn what_arrives_while_the_queue_is_taken_is_left() {
    let (send, mut queue) = mpsc::channel(8);
    for n in 0..3 {
        send.try_send(n).expect("room");
    }
    let mut taken = Vec::new();
    take_queued(&mut queue, |n| {
        taken.push(n);
        // one more for each one taken, as a sender without a pause does; it ends at ten, so that a red run ends
        if n < 10 {
            send.try_send(n + 3).expect("room");
        }
    });
    assert_eq!(taken, [0, 1, 2]);
}

// the jobs service holds what a client's connection follows: it is told that the connection closed
#[test]
fn the_jobs_service_is_told_of_a_closed_connection() {
    crate::clock::on_virtual(async {
        let mut r = rig_of(Service::Runners, BUILD, true, false, false, false);
        let (probe, _end) = r.start().await;
        r.until("running", |r| r.state() == ServiceState::Running)
            .await;
        r.services.conn_ended(7);
        let closed = format!("{CLOSED} 7");
        r.until("the close is told", |_| {
            saman::lock(&probe.asked).contains(&closed)
        })
        .await;
        r.end().await;
    });
}

// a jobs service that the supervisor gave up holds no session back
#[test]
fn a_jobs_service_that_is_down_for_good_is_not_taken_as_jobs() {
    crate::clock::on_virtual(async {
        let mut r = rig_of(Service::Runners, "another-build", true, false, false, false);
        assert!(r.services.live().has_jobs("s1"), "not known yet");
        let (_probe, _end) = r.start().await;
        r.until("down", |r| r.state() == ServiceState::Down).await;
        assert!(!r.services.live().has_jobs("s1"), "down for good");
        r.end().await;
    });
}

// the queue ends its own process with a code of its own: `services/list` says what that was, for the runners alone
#[test]
fn the_end_that_the_queue_forces_has_its_reason_in_words() {
    let state = ChildState::Down {
        reason: DownReason::Intensity {
            restarts: 3,
            within: Duration::from_secs(60),
            how: How::Exit(leidangr::runners::queue::FORCED_EXIT),
        },
    };
    let said = why(Service::Runners, &state).expect("it is down");
    assert!(said.contains("writer was stuck"), "{said}");
    let other = why(Service::Index, &state).expect("it is down");
    assert!(other.contains("exited with code"), "{other}");
}
