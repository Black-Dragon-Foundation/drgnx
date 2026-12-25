//! The jobs service's side of its link (`ratatoskr service runners`): the rows of `exec/*`, `jobs/*` and `runners/*`
//! that the hub forwards, with the hub behind the link ([`leidangr::port`]).

use crate::link::Link;
use crate::service_child::{Handler, Served};
use crate::services::Boxed;
#[cfg(all(unix, not(target_os = "android")))]
use leidangr::port::{RunnerName, RunnerPut, hub};
#[cfg(all(unix, not(target_os = "android")))]
use leidangr::runners::registry::{Record, Store};
#[cfg(all(unix, not(target_os = "android")))]
use mimir::BoxFuture;
use runstav::service::LinkCaller;
use runstav::wire;
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

mod cards;
mod check_ends;
mod compose;
mod conns;
mod disk;
#[cfg(all(unix, not(target_os = "android")))]
mod history;
mod host;
mod keys;
mod live;
mod projects;
mod settings;
#[cfg(test)]
mod tests;

#[cfg(test)]
use compose::{Jobs, compose};
pub use compose::{NEEDS, composed};

/// The bound of a question to the hub that only reads. A call that writes has none: it ends with the link, and is sent
/// again by the same key.
pub const ANSWER_WITHIN: Duration = Duration::from_secs(60);

/// The bound of a wait for a generation that an answer carries.
pub const GENERATION_WITHIN: Duration = Duration::from_secs(10);

/// The hub's `__test_runner_line` as its call into this service: the text, answered by whether a runner wrote it.
#[cfg(feature = "test-hooks")]
pub(crate) const TEST_RUNNER_LINE: &str = "test/runner-line";

/// The handler of the jobs service, whose hub is at the other end of HUB.
pub fn handler(_hub: Arc<Link>) -> Arc<dyn Handler> {
    Arc::new(Service)
}

/// The registry's store over the link: the records are in the hub's `work.db`.
#[cfg(all(unix, not(target_os = "android")))]
pub struct Records(pub Arc<Link>);

#[cfg(all(unix, not(target_os = "android")))]
impl Records {
    async fn ask(&self, method: &str, params: Value) -> Result<Value, String> {
        let asked = self
            .0
            .call(method, params, None)
            .map_err(|e| format!("the hub does not answer: {e:?}"))?;
        match asked.await {
            Ok(Ok(answer)) => Ok(answer.result),
            Ok(Err(e)) => Err(e.message),
            Err(_) => Err("the hub does not answer".to_string()),
        }
    }
}

#[cfg(all(unix, not(target_os = "android")))]
impl Store for Records {
    fn list(&self) -> BoxFuture<'_, Result<Vec<Record>, String>> {
        Box::pin(async move {
            let asked = self.ask(hub::RUNNER_ROWS, Value::Null);
            // timer: deadline — a hub that lives and does not answer sends no event
            let rows = match crate::clock::timeout(ANSWER_WITHIN, asked).await {
                Ok(rows) => rows?,
                Err(_elapsed) => return Err("the hub did not answer in time".to_string()),
            };
            serde_json::from_value(rows).map_err(|e| e.to_string())
        })
    }

    fn put<'a>(&'a self, r: &'a Record) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let params = serde_json::json!(RunnerPut { record: r.clone() });
            self.ask(hub::RUNNER_PUT, params).await.map(drop)
        })
    }

    fn remove<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let params = serde_json::json!(RunnerName {
                name: name.to_string()
            });
            self.ask(hub::RUNNER_REMOVE, params).await.map(drop)
        })
    }
}

struct Service;

impl Handler for Service {
    fn call(
        self: Arc<Self>,
        _method: String,
        _params: Value,
        _caller: Option<LinkCaller>,
    ) -> Boxed<'static, Result<Served, wire::Error>> {
        Box::pin(async {
            Ok(Served {
                result: Value::Null,
                ignored: Vec::new(),
                generation: 0,
            })
        })
    }
}
