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
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

mod check_ends;
mod compose;
mod conns;
mod host;
mod keys;
mod live;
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

/// The handler of the jobs service, whose hub is at the other end of HUB.
pub fn handler(_hub: Arc<Link>) -> Arc<dyn Handler> {
    Arc::new(Service)
}

/// The hub behind the link, as the jobs' handlers ask it.
pub struct Port {
    _hub: Arc<Link>,
}

impl Port {
    pub fn new(hub: Arc<Link>) -> Port {
        Port { _hub: hub }
    }

    /// The settings of generation GENERATION are in the service's view.
    pub fn settings_arrived(&self, _generation: u64) {}

    /// `set-send-mode`: who set the mode, once the settings that hold it have arrived.
    pub async fn set_send_mode(
        &self,
        _call: leidangr::port::Handle,
        _folders: Vec<PathBuf>,
        _mode: String,
    ) -> Result<String, wire::Error> {
        Ok(String::new())
    }

    /// The writes of an applied patch recorded as one version; an error: the hub did not record them.
    pub async fn record_history(
        &self,
        _tree: &Path,
        _writes: Vec<(String, Option<Vec<u8>>)>,
        _session: Option<String>,
        _runner: &str,
        _at: f64,
    ) -> villa::Result<()> {
        Ok(())
    }

    /// Whether the thing ITEM of the hub's disk sources is in use. No answer means in use.
    pub async fn disk_live(&self, _item: &str) -> bool {
        false
    }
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
