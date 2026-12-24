//! The composition of `ratatoskr service runners`: the settings' view, the runner with its stores and queue, and its
//! hooks, each a call to the hub behind the link ([`leidangr::port`]).
//!
//! The runner opens at the first settings data, which the hub sends before all other lines. So the service is `running`
//! only with an open queue. The store is the hub's `exec` folder: a hub with this service opens no runner of its own.

use crate::link::Link;
use crate::service_child::{Handler, Served};
use crate::services::{Boxed, Needs};
use hattr::View;
use leidangr::exec::{Events, Hooks, Runner, SessionMachines, Work};
use leidangr::port::{self, hub, service, service_events};
use norn::write::exec::{ExecEnd, ExecNew};
use runstav::service::{LinkCaller, SETTINGS};
use runstav::wire::{self, ErrorCode};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};

/// What the jobs service declares: the settings that its rows and its queue read, and the variables of the builds that
/// tests make.
pub const NEEDS: Needs = Needs {
    env: &[
        "DRGNX_RUNNER_BUNDLES",
        "DRGNX_TEST_HUB_BOOT_ID",
        "DRGNX_TEST_JOB_SLOTS",
        "DRGNX_TEST_RUNNER_LINK",
    ],
    env_prefixes: &[],
    settings: &[
        "agents.job-memory",
        "jobs.sizing",
        "runners.heavy",
        "runners.image",
        "runners.job-keys",
        "runners.jobs-overlay",
        "runners.mac-toolchains",
        "runners.mac-tools",
        "runners.origin-key",
        "runners.project-visibility",
        "runners.send",
        "runners.shared-overlay",
        "runners.weight",
    ],
    secrets: &[],
};

/// The handler of the jobs service whose log folder is DIR (`<hub>/service/runners`).
pub fn composed(dir: &Path) -> Arc<dyn Handler> {
    let hub_dir = dir.parent().and_then(Path::parent).unwrap_or(dir);
    Arc::new(Jobs(Arc::new(Inner {
        exec_root: hub_dir.join("exec"),
        link: OnceLock::new(),
        view: RwLock::new(None),
        runner: Runner::default(),
    })))
}

struct Inner {
    exec_root: PathBuf,
    link: OnceLock<Arc<Link>>,
    view: RwLock<Option<View>>,
    runner: Runner,
}

struct Jobs(Arc<Inner>);

fn internal(e: impl std::fmt::Display) -> wire::Error {
    wire::Error::new(ErrorCode::Internal, e.to_string())
}

impl Inner {
    /// A call into the hub. No answer is `Unavailable`; the hub's refusal keeps its words.
    async fn ask<T: DeserializeOwned>(&self, method: &str, params: Value) -> villa::Result<T> {
        let gone = || villa::Error::unavailable("the hub does not answer");
        let link = self.link.get().ok_or_else(gone)?;
        let asked = link.call(method, params, None).map_err(|_| gone())?;
        let answer = asked
            .await
            .map_err(|_| gone())?
            .map_err(|e| villa::Error::refused(e.message))?;
        serde_json::from_value(answer.result).map_err(|e| villa::Error::internal(e.to_string()))
    }

    /// The settings are DATA from now on.
    fn settings(&self, data: &Value) -> villa::Result<()> {
        let view = View::new(data)?;
        *self
            .view
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(view);
        Ok(())
    }

    fn setting(&self, name: &str) -> Option<Value> {
        let view = self
            .view
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        view.as_ref()?.effective(name, None).ok().map(|(v, _)| v)
    }

    /// Opens the runner over the hooks, once.
    async fn open(self: &Arc<Self>) -> villa::Result<()> {
        if self.runner.is_open() {
            return Ok(());
        }
        let inner = self.clone();
        crate::clock::blocking(move |b| {
            let mut hooks = Hooks {
                work: Some(inner.clone() as Arc<dyn Work>),
                events: Some(inner.clone() as Arc<dyn Events>),
                sessions: Some(inner.clone() as Arc<dyn SessionMachines>),
                bundles: Some(crate::runners::methods::bundles(b)),
                log_watch: Some(Arc::new(crate::exec::log_watch::watch)),
                ..Hooks::new(b)
            };
            if let Some(Value::String(memory)) = inner.setting("agents.job-memory") {
                hooks.memory = memory;
            }
            // test-hooks: admission by this many slots, as the hub's composition takes it
            #[cfg(feature = "test-hooks")]
            if let Some(n) = stig::var("DRGNX_TEST_JOB_SLOTS").and_then(|n| n.parse().ok()) {
                hooks.admission = leidangr::runners::local::Admission::Fixed(n);
            }
            inner.runner.open(b, inner.exec_root.clone(), hooks);
        })
        .await
        .map_err(|e| villa::Error::internal(e.to_string()))
    }
}

impl Work for Inner {
    fn started(&self, new: ExecNew) -> Boxed<'_, villa::Result<String>> {
        Box::pin(self.ask(hub::WORK_STARTED, json!(port::WorkStarted { new })))
    }

    fn ended(&self, entity: String, end: ExecEnd) -> Boxed<'_, villa::Result<()>> {
        Box::pin(self.ask(hub::WORK_ENDED, json!(port::WorkEnded { entity, end })))
    }
}

impl Events for Inner {
    fn broadcast(&self, event: &str, data: Value) {
        let told = json!(port::Broadcast {
            event: event.to_string(),
            data,
        });
        if let Some(link) = self.link.get()
            && !link.event(service_events::BROADCAST, told)
        {
            tracing::debug!(event, "not told: the link has ended");
        }
    }
}

impl SessionMachines for Inner {
    fn read(&self) -> Boxed<'_, villa::Result<Vec<(String, String)>>> {
        Box::pin(self.ask(hub::SESSIONS_READ, Value::Null))
    }

    fn keep(&self, sid: &str, machine: &str) {
        let Some(link) = self.link.get() else {
            return;
        };
        let kept = json!(port::SessionsKeep {
            sid: sid.to_string(),
            machine: machine.to_string(),
        });
        // the line is queued now, in the order of the moves; its answer is not waited for
        if link.call(hub::SESSIONS_KEEP, kept, None).is_err() {
            tracing::warn!(
                sid,
                "the session's machine is not kept: the hub does not answer"
            );
        }
    }
}

impl Handler for Jobs {
    fn call(
        self: Arc<Self>,
        method: String,
        params: Value,
        _caller: Option<LinkCaller>,
    ) -> Boxed<'static, Result<Served, wire::Error>> {
        let inner = self.0.clone();
        Box::pin(async move {
            let result = match method.as_str() {
                SETTINGS => {
                    inner.settings(&params).map_err(internal)?;
                    inner.open().await.map_err(internal)?;
                    Value::Bool(true)
                }
                service::BUSY_IN => {
                    let asked: port::BusyIn = serde_json::from_value(params)
                        .map_err(|e| wire::Error::new(ErrorCode::InvalidParams, e.to_string()))?;
                    Value::Bool(inner.runner.busy_in_tree(&asked.top).await)
                }
                _ => {
                    return Err(wire::Error::new(
                        ErrorCode::NoMethod,
                        format!("the jobs service takes no such call: {method}"),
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

    fn linked(&self, link: Arc<Link>) {
        if self.0.link.set(link).is_err() {
            tracing::warn!("the jobs service was linked two times");
        }
    }

    fn event(&self, event: &str, data: Value) {
        if event == SETTINGS
            && let Err(e) = self.0.settings(&data)
        {
            tracing::warn!("the settings: {e}");
        }
    }

    fn prepare_stop(self: Arc<Self>) -> Boxed<'static, ()> {
        let inner = self.0.clone();
        Box::pin(async move {
            inner.runner.end_networked().await;
            inner.runner.stop_tasks().await;
            let closed =
                crate::clock::blocking(move |b| drop(inner.runner.shutdown_queue(b))).await;
            if let Err(e) = closed {
                tracing::warn!("the queue did not stop: {e}");
            }
        })
    }
}
