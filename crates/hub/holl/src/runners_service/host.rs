//! The jobs' handlers' view of the hub from the jobs service ([`leidangr::host::Host`]): the runner and the registry are
//! here, the settings are a view of the hub's, and each thing that the hub decides is a call over the link
//! ([`leidangr::port`]). A call is named by its handle, and the hub finds the caller by it.

use super::compose::Inner;
use hattr::host::{Boxed, Reader};
use leidangr::exec::Runner;
use leidangr::exec::feed::Delivery;
use leidangr::host::{Facts, HandlerSetting, Host, Tell, Verdict};
use leidangr::port::{self, hub, service_events};
use runstav::wire::Error;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;

impl Reader for Inner {
    fn reads(&self) -> Arc<dyn hattr::reads::Reads> {
        Arc::new(self.views())
    }

    fn bus(&self) -> &straumr::Bus {
        &self.bus
    }

    fn broadcast(&self, event: &str, data: Value) {
        leidangr::exec::Events::broadcast(self, event, data);
    }
}

/// An event's way to a connection of the hub's. Its delivery is the hub's: here it is sent while the link lives.
struct LinkTell(Arc<crate::link::Link>);

impl Tell for LinkTell {
    fn tell(&self, conn: u64, event: &str, data: Value, lossy: bool) -> Delivery {
        let told = json!(port::Tell {
            conn,
            event: event.to_string(),
            data,
            lossy,
        });
        if self.0.event(service_events::TELL, told) {
            Delivery::Sent
        } else {
            Delivery::Gone
        }
    }
}

/// With no link there is nobody to tell.
struct NoTell;

impl Tell for NoTell {
    fn tell(&self, _: u64, _: &str, _: Value, _: bool) -> Delivery {
        Delivery::Gone
    }
}

impl Host for Inner {
    type Call = port::Handle;

    fn exec(&self) -> &Runner {
        &self.runner
    }

    fn local_day(&self, secs: u64) -> i64 {
        crate::backup_timer::local(secs).day
    }

    fn job_keys(&self) -> &Arc<leidangr::runners::keys::Keys> {
        &self.keys
    }

    #[cfg(all(unix, not(target_os = "android")))]
    fn registry(&self) -> Option<Arc<leidangr::runners::registry::Registry>> {
        self.registry.get().cloned()
    }

    fn worktree<'a>(&'a self, call: &'a Self::Call) -> Boxed<'a, villa::Result<Option<PathBuf>>> {
        Box::pin(self.read(hub::WORKTREE, json!(port::Of { call: *call })))
    }

    fn judge<'a>(
        &'a self,
        call: &'a Self::Call,
        action: norn::matrix::Action,
        facts: Facts,
    ) -> Boxed<'a, villa::Result<Verdict>> {
        let asked = json!(port::Judge {
            call: *call,
            action,
            facts,
        });
        Box::pin(self.ask(hub::JUDGE, asked))
    }

    fn keys_protected(&self) -> Boxed<'_, villa::Result<Result<(), Error>>> {
        Box::pin(self.read(hub::KEYS_PROTECTED, Value::Null))
    }

    fn key_env_names(&self) -> Boxed<'_, villa::Result<Vec<String>>> {
        Box::pin(self.read(hub::KEY_ENV_NAMES, Value::Null))
    }

    fn push_refusal<'a>(&'a self, argv: &'a [String]) -> Boxed<'a, villa::Result<Option<String>>> {
        let asked = json!(port::PushRefusal {
            argv: argv.to_vec()
        });
        Box::pin(self.read(hub::PUSH_REFUSAL, asked))
    }

    fn project_names<'a>(&'a self, cwd: &'a Path) -> Boxed<'a, villa::Result<Vec<String>>> {
        let asked = json!(port::ProjectNames {
            cwd: cwd.to_path_buf()
        });
        Box::pin(self.read(hub::PROJECT_NAMES, asked))
    }

    fn setting<'a>(
        &'a self,
        projects: &'a [String],
        key: HandlerSetting,
    ) -> Boxed<'a, villa::Result<Option<Value>>> {
        Box::pin(async move {
            let reads = self.views();
            let (view, name) = (reads.view()?, key.key());
            for project in projects {
                let (value, seen) = view.effective(name, Some(project))?;
                if seen {
                    return Ok(Some(value));
                }
            }
            view.effective(name, None).map(|(value, _)| Some(value))
        })
    }

    fn local_send_mode<'a>(&'a self, at: &'a Path) -> Boxed<'a, villa::Result<Option<Value>>> {
        let asked = json!(port::LocalSendMode {
            at: at.to_path_buf()
        });
        Box::pin(self.read(hub::LOCAL_SEND_MODE, asked))
    }

    fn set_send_mode<'a>(
        &'a self,
        call: &'a Self::Call,
        folders: Vec<PathBuf>,
        mode: String,
    ) -> Boxed<'a, villa::Result<Result<String, Error>>> {
        let asked = json!(port::SetSendMode {
            call: *call,
            folders,
            mode,
        });
        Box::pin(async move {
            let set: Result<port::SendModeSet, Error> = self.ask(hub::SET_SEND_MODE, asked).await?;
            let set = match set {
                Ok(set) => set,
                Err(refused) => return Ok(Err(refused)),
            };
            // the answer can overtake the settings that hold the mode
            self.arrived(set.settings).await?;
            Ok(Ok(set.by))
        })
    }

    fn checks_shown(&self) -> Boxed<'_, villa::Result<usize>> {
        Box::pin(self.read(hub::CHECKS_SHOWN, Value::Null))
    }

    fn container_caps(&self) -> Boxed<'_, villa::Result<jord::linux::podman::Caps>> {
        Box::pin(self.read(hub::CONTAINER_CAPS, Value::Null))
    }

    fn key_audit(&self) -> Boxed<'_, villa::Result<Vec<runstav::methods::runners::AuditRow>>> {
        Box::pin(self.read(hub::KEY_AUDIT, Value::Null))
    }

    fn teller(&self) -> Arc<dyn Tell> {
        match self.link.get() {
            Some(link) => Arc::new(LinkTell(link.clone())),
            None => Arc::new(NoTell),
        }
    }

    fn runners_changed(
        &self,
        runners: Vec<runstav::methods::runners::Runner>,
    ) -> Boxed<'_, villa::Result<()>> {
        let asked = json!(port::RunnersChanged { runners });
        Box::pin(self.ask(hub::RUNNERS_CHANGED, asked))
    }

    fn runners_cursor(&self) -> Boxed<'_, villa::Result<straumr::Cursor>> {
        Box::pin(self.read(hub::RUNNERS_CURSOR, Value::Null))
    }
}
