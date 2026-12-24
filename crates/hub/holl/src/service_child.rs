//! The side of a service process (docs/develop/hub.md, "Services"): it says `link/hello` on the link its hub gave it,
//! answers the hub's calls until the link ends, and then ends. It answers nothing after the end.

use crate::link::{Incoming, Link, LinkAnswer};
use crate::services::Boxed;
use runstav::service::{GONE, HELLO, Hello, LinkCaller, Service};
use runstav::wire;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use tokio::net::UnixStream;
use tokio::signal::unix::{SignalKind, signal};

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
}

/// What a service does with what its hub sends.
pub trait Handler: Send + Sync + 'static {
    /// Serves the call METHOD with PARAMS, made by CALLER.
    fn call(
        self: Arc<Self>,
        method: String,
        params: Value,
        caller: Option<LinkCaller>,
    ) -> Boxed<'static, Result<Served, wire::Error>>;

    /// The link has ended: before the calls in flight are dropped.
    fn ended(&self) {}

    /// An event of the hub.
    fn event(&self, _event: &str, _data: Value) {}

    /// The link, once, before any call: for what the service tells the hub on its own.
    fn linked(&self, _link: Arc<Link>) {}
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
    while let Some(message) = incoming.recv().await {
        match message {
            Incoming::Request(request) => {
                let link = link.clone();
                running.retain(|_, task| !task.is_finished());
                let id = request.id;
                // called here, in the order of the lines: only its future runs in a task
                let call = handler
                    .clone()
                    .call(request.method, request.params, request.caller);
                let task = saman::spawn("service:call", async move {
                    let reply = call.await;
                    link.answer(
                        id,
                        reply.map(|served| LinkAnswer {
                            id,
                            result: served.result,
                            ignored: served.ignored,
                        }),
                    );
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
            Incoming::Event(event) => handler.event(&event.event, event.data),
        }
    }
    Ok(())
}

/// The service's runtime has this many workers, as the hub's: the watchdog runs one canary on each.
const WORKERS: usize = 2;

/// `ratatoskr service NAME DIR SOCKET`: serves the service NAME on the link its hub gave it as descriptor 3, until the
/// link ends or a SIGTERM or SIGINT. Its log and its stall records are in DIR; its control socket is beside SOCKET. It
/// has the hub's own watchdog and forced end, so one that stalls ends and the hub starts it again.
pub fn run(name: &str, dir: &Path, socket: &Path) -> villa::Result<()> {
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
        follows: Vec::new(),
    };
    let handler = handler(service)?;
    let runtime = saman::Executor::tuned(WORKERS, |_| {})?;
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
        let threshold =
            crate::stall::threshold(stig::var("DRGNX_RATATOSKR_STALL_MS").as_deref(), false);
        let watchdog = threshold.map(|t| crate::stall::start(t, WORKERS, None));
        let stop = Arc::new(vaka::control::Stop::new());
        let published = vaka::control::Published::new(crate::version::commit());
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

/// The handler of SERVICE: the probe of a test, until the service has its own.
#[cfg(feature = "test-hooks")]
fn handler(_: Service) -> villa::Result<Arc<dyn Handler>> {
    Ok(Arc::new(probe::Probe::default()))
}

#[cfg(not(feature = "test-hooks"))]
fn handler(service: Service) -> villa::Result<Arc<dyn Handler>> {
    Err(villa::Error::unavailable(format!(
        "the {} service is not a process yet",
        service.name()
    )))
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
    }

    /// A call that is held: counted when the service gives it up.
    struct Held(Arc<Probe>);

    impl Drop for Held {
        fn drop(&mut self) {
            self.0.dropped.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl Handler for Probe {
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
        fn ended(&self) {
            self.note_end();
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
