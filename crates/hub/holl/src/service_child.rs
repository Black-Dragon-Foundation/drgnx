//! The side of a service process (docs/develop/hub.md, "Services"): it says `link/hello` on the link its hub gave it,
//! answers the hub's calls until the link ends, and then ends. It answers nothing after the end.

use crate::link::{Incoming, Link, LinkAnswer};
use crate::services::Boxed;
use runstav::service::{HELLO, Hello, LinkCaller, Service};
use runstav::wire;
use serde_json::Value;
use std::sync::Arc;
use tokio::net::UnixStream;

/// What a service does with what its hub sends.
pub trait Handler: Send + Sync + 'static {
    /// Serves the call METHOD with PARAMS, made by CALLER.
    fn call(
        &self,
        method: String,
        params: Value,
        caller: Option<LinkCaller>,
    ) -> Boxed<'_, Result<Value, wire::Error>>;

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
    let mut running: Vec<saman::Task<()>> = Vec::new();
    while let Some(message) = incoming.recv().await {
        match message {
            Incoming::Request(request) => {
                let (handler, link) = (handler.clone(), link.clone());
                running.retain(|task| !task.is_finished());
                running.push(saman::spawn("service:call", async move {
                    let reply = handler
                        .call(request.method, request.params, request.caller)
                        .await;
                    link.answer(
                        request.id,
                        reply.map(|result| LinkAnswer {
                            id: request.id,
                            result,
                            ignored: Vec::new(),
                            truncated: Vec::new(),
                        }),
                    );
                }));
            }
            Incoming::Event(event) => handler.event(&event.event, event.data),
        }
    }
    Ok(())
}

/// `ratatoskr service NAME`: serves the service NAME on the link its hub gave it as descriptor 3, until the link ends.
pub fn run(name: &str) -> villa::Result<()> {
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
    saman::block_on_current(async move {
        let stream = UnixStream::from_std(stream).map_err(|e| villa::Error::io(e.to_string()))?;
        serve(stream, hello, handler).await
    })
}

/// The handler of SERVICE: the probe of a test, until the service has its own.
#[cfg(feature = "test-hooks")]
fn handler(_: Service) -> villa::Result<Arc<dyn Handler>> {
    Ok(Arc::new(probe::Probe))
}

#[cfg(not(feature = "test-hooks"))]
fn handler(service: Service) -> villa::Result<Arc<dyn Handler>> {
    Err(villa::Error::unavailable(format!(
        "the {} service is not a process yet",
        service.name()
    )))
}

/// The service of the tests (`DRGNX_TEST_PROBE`): `probe/echo` answers its params and its process id, `probe/hold`
/// never answers.
#[cfg(feature = "test-hooks")]
mod probe {
    use super::{Boxed, Handler, LinkCaller, Value, wire};
    use serde_json::json;

    pub(super) struct Probe;

    impl Handler for Probe {
        fn call(
            &self,
            method: String,
            params: Value,
            _: Option<LinkCaller>,
        ) -> Boxed<'_, Result<Value, wire::Error>> {
            Box::pin(async move {
                match method.as_str() {
                    "probe/hold" => std::future::pending().await,
                    runstav::service::SETTINGS => Ok(Value::Bool(true)),
                    "probe/echo" => Ok(json!({"echo": params, "pid": std::process::id()})),
                    other => Err(wire::Error::new(
                        wire::ErrorCode::NoMethod,
                        format!("the probe has no {other}"),
                    )),
                }
            })
        }
    }
}
