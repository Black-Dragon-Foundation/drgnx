//! The composition of `ratatoskr service runners`: the settings' view, the runner with its stores and queue, and its
//! hooks, each a call to the hub behind the link ([`leidangr::port`]).
//!
//! The runner opens at the first settings data, which the hub sends before all other lines. So the service is `running`
//! only with an open queue. The store is the hub's `exec` folder: a hub with this service opens no runner of its own.

use super::live::{self, Told};
use super::settings::QueueSettings;
use crate::front::DumpedQueue;
use crate::front::index::linked::Line;
use crate::link::Link;
use crate::service_child::{Handler, Served};
use crate::services::{Boxed, Needs};
use bifrost::upstream::CERT_VARS;
use forseti::disk::policy::OwnerCaps;
use hattr::View;
#[cfg(all(unix, not(target_os = "android")))]
use leidangr::exec::ReturnedHistory;
use leidangr::exec::methods::{SealedRun, start_as};
use leidangr::exec::{Events, Hooks, Runner, SessionMachines, Work};
use leidangr::port::{self, calls, hub, hub_events, service, service_events};
use leidangr::runners::disk_policy::policy_for;
use leidangr::runners::leases::Leases;
use leidangr::runners::queue::SendMode;
use norn::write::exec::{ExecEnd, ExecNew};
use runstav::service::{LinkCaller, SETTINGS};
use runstav::stores::{Kind, Stores};
use runstav::wire::{self, ErrorCode};
use serde::Deserialize as _;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock};
use tokio::sync::watch;

/// What the jobs service declares: the settings that its rows and its queue read, and the variables of the builds that
/// tests make.
pub const NEEDS: Needs = Needs {
    // no variable that names a proxy: it can hold a password, and the job environment brings it (`composed`)
    env: &[
        "DRGNX_RUNNER_BUNDLES",
        // what ssh, podman and the user's session need
        "SSH_AUTH_SOCK",
        "KRB5CCNAME",
        "USER",
        "LOGNAME",
        "DBUS_SESSION_BUS_ADDRESS",
        CERT_VARS[0],
        CERT_VARS[1],
        #[cfg(feature = "test-hooks")]
        urdr::pressure::NEVER_MOVED_VAR,
        #[cfg(feature = "test-hooks")]
        "TEST_OUTPUT_KEYS",
        #[cfg(feature = "test-hooks")]
        "DRGNX_TEST_HUB_BOOT_ID",
        #[cfg(feature = "test-hooks")]
        "DRGNX_TEST_JOB_SLOTS",
        #[cfg(feature = "test-hooks")]
        "DRGNX_TEST_RUNNER_LINK",
        #[cfg(feature = "test-hooks")]
        crate::service_child::test_clock::VAR,
        #[cfg(feature = "test-hooks")]
        "DRGNX_TEST_PLAIN_JOBS",
        #[cfg(feature = "test-hooks")]
        "RATATOSKR_TEST_EXEC_START_HELD",
        #[cfg(feature = "test-hooks")]
        "DRGNX_TEST_LAUNCH_HELD",
    ],
    env_prefixes: &[
        #[cfg(feature = "test-hooks")]
        "DRGNX_TEST_CLOUD_ENDPOINT_",
    ],
    settings: &[
        "agents.job-memory",
        "disk.*",
        "jobs.ended-days",
        "jobs.manifests-per-key",
        "jobs.quiet-minutes",
        "jobs.sizing",
        "jobs.wait-limit",
        "retention.disk-evictions-days",
        "retention.disk-evictions-rows",
        "retention.graph-event-days",
        "retention.job-check-days",
        "retention.outbox-days",
        "retention.req-days",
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
#[cfg(test)]
pub fn composed(dir: &Path) -> Arc<dyn Handler> {
    composed_at(dir, Stores::under(hub_of(dir)))
}

/// The handler of the jobs service whose log folder is DIR, with the `jobs.db` of STORES.
pub fn composed_at(dir: &Path, stores: Stores) -> Arc<dyn Handler> {
    let inner = compose_at(dir, stores);
    // the cloud client and the credential command take their proxy from the job environment, as it is at each use
    let shell = inner.shell.clone();
    bifrost::upstream::use_proxies(move |name| shell.var_os(name)?.into_string().ok());
    Arc::new(Jobs(inner))
}

/// The hub's folder, of the service's log folder DIR.
pub fn hub_of(dir: &Path) -> &Path {
    dir.parent().and_then(Path::parent).unwrap_or(dir)
}

/// [`compose_at`] with the stores in the hub's folder.
#[cfg(test)]
pub(super) fn compose(dir: &Path) -> Arc<Inner> {
    compose_at(dir, Stores::under(hub_of(dir)))
}

/// The jobs service over its folder DIR with the `jobs.db` of STORES, before it is a handler.
pub(super) fn compose_at(dir: &Path, stores: Stores) -> Arc<Inner> {
    let hub_dir = hub_of(dir);
    let bus = straumr::Bus::new(straumr::Limits::default());
    let runner = Runner::with_bus(bus.clone());
    // the hub takes each job's end ([`live::follow`]): a job that ended stays busy in its tree until then, also one that
    // the open below finds ended
    runner.settling();
    Arc::new(Inner {
        stores,
        exec_root: hub_dir.join("exec"),
        link: OnceLock::new(),
        view: RwLock::new(None),
        queue_settings: RwLock::new(None),
        generation: watch::channel(0).0,
        runner,
        keys: Arc::new(leidangr::runners::keys::Keys::leased()),
        bus,
        tree: saman::tree::Tree::strict("runners-service", saman::tree::Mode::InOrder),
        #[cfg(all(unix, not(target_os = "android")))]
        registry: OnceLock::new(),
        told: Told::default(),
        cards: Mutex::default(),
        shell: Default::default(),
        key_envs: Arc::default(),
        shell_here: AtomicBool::new(false),
        trying: AtomicBool::new(false),
        conns: super::conns::Conns::default(),
        nevers: Default::default(),
        #[cfg(all(feature = "test-hooks", unix, not(target_os = "android")))]
        played: crate::runners::methods::played_dir()
            .map(std::sync::OnceLock::from)
            .unwrap_or_default(),
    })
}

pub(super) struct Inner {
    exec_root: PathBuf,
    /// Where `jobs.db` is.
    stores: Stores,
    pub(super) link: OnceLock<Arc<Link>>,
    /// The hub's settings as they came last.
    view: RwLock<Option<Arc<View>>>,
    /// What the queue reads of that view.
    queue_settings: RwLock<Option<Arc<QueueSettings>>>,
    /// The generation of that view.
    pub(super) generation: watch::Sender<u64>,
    pub(super) runner: Runner,
    /// Set while a call tries to open a queue that was kept closed: one try at a time ([`Inner::try_again`]).
    trying: AtomicBool,
    /// The job keys that the service leases for its jobs ([`super::keys`]).
    pub(super) keys: Arc<leidangr::runners::keys::Keys>,
    /// The service's own bus: its job store publishes there, and the hub is told of each of its stores.
    pub(super) bus: straumr::Bus,
    /// The owners of the registry's tasks, ended at prepare-stop.
    pub(super) tree: saman::tree::Tree,
    /// The folder of the runners that a test plays, in place of ssh.
    #[cfg(all(feature = "test-hooks", unix, not(target_os = "android")))]
    pub(super) played: OnceLock<PathBuf>,
    #[cfg(all(unix, not(target_os = "android")))]
    pub(super) registry: OnceLock<Arc<leidangr::runners::registry::Registry>>,
    /// This machine's addresses and ports, as a job's proxy refuses them.
    pub(super) nevers: kanna::nevers::Nevers,
    /// The count of the changes of each job's cards, while the job has them.
    cards: Mutex<HashMap<String, watch::Sender<u64>>>,
    /// The environment that a job starts with, and the providers' key variables, as the hub sent them last.
    pub(super) shell: stofn::shell_env::ShellEnv,
    pub(super) key_envs: Arc<RwLock<Vec<String>>>,
    /// Whether the hub has sent them: the queue opens only then.
    shell_here: AtomicBool,
    /// What the hub was told of the live jobs.
    pub(super) told: Told,
    /// The clients' connections that have calls open here.
    pub(super) conns: super::conns::Conns,
}

/// The settings by name, as the view holds them now.
pub(super) struct Views(Option<Arc<View>>);

impl Views {
    pub(super) fn view(&self) -> villa::Result<&View> {
        self.0
            .as_deref()
            .ok_or_else(|| villa::Error::unavailable("no settings have come from the hub yet"))
    }
}

impl hattr::reads::Reads for Views {
    fn read(&self, name: &str) -> villa::Result<Value> {
        hattr::reads::Reads::read(self.view()?, name)
    }

    fn read_strict(&self, name: &str, project: &str) -> villa::Result<(Value, bool)> {
        self.view()?.read_strict(name, project)
    }

    fn read_sent(&self, name: &str, project: &str) -> villa::Result<Option<Value>> {
        self.view()?.read_sent(name, project)
    }

    fn generation(&self) -> u64 {
        self.0.as_ref().map_or(0, |v| v.generation())
    }
}

pub(super) struct Jobs(pub(super) Arc<Inner>);

fn internal(e: impl std::fmt::Display) -> wire::Error {
    wire::Error::new(ErrorCode::Internal, e.to_string())
}

impl Inner {
    /// The changes of job JOB's cards from now on.
    pub(super) fn card_changes(&self, job: &str) -> watch::Receiver<u64> {
        saman::lock(&self.cards)
            .entry(job.to_string())
            .or_insert_with(|| watch::channel(0).0)
            .subscribe()
    }

    /// One holder of job JOB's cards ends; true: it was the last.
    pub(super) fn cards_ended(&self, job: &str) -> bool {
        let mut cards = saman::lock(&self.cards);
        // the holder that ends has its receiver still
        let last = cards.get(job).is_some_and(|c| c.receiver_count() <= 1);
        if last {
            cards.remove(job);
        }
        last
    }

    /// `jobs-port/card-changed`.
    fn card_changed(&self, data: &Value) -> villa::Result<()> {
        let changed = port::CardChanged::deserialize(data)
            .map_err(|e| villa::Error::invalid(e.to_string()))?;
        if let Some(cards) = saman::lock(&self.cards).get(&changed.job) {
            cards.send_modify(|n| *n += 1);
        }
        Ok(())
    }

    /// `jobs-port/shell-env`: a job that started keeps what it had, the next start takes this.
    fn shell_env(&self, data: &Value) -> villa::Result<()> {
        let said = port::ShellVars::deserialize(data).map_err(|_| {
            villa::Error::invalid("the environment of the hub's line does not read")
        })?;
        *self
            .key_envs
            .write()
            .unwrap_or_else(PoisonError::into_inner) = said.key_envs;
        self.shell.replace(said.vars);
        self.shell_here.store(true, Ordering::SeqCst);
        Ok(())
    }

    /// Tries again to open a queue that the hub's refusal kept closed: each call of the hub or of a client is a new try,
    /// with no timer. A call that comes while another one tries takes the refusal as it stands.
    async fn try_again(self: &Arc<Self>) -> villa::Result<()> {
        struct Done<'a>(&'a AtomicBool);
        impl Drop for Done<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::SeqCst);
            }
        }
        if self.runner.closed().is_none()
            || !self.can_open()
            || self.trying.swap(true, Ordering::SeqCst)
        {
            return Ok(());
        }
        let _done = Done(&self.trying);
        self.open().await
    }

    /// Whether what the queue opens with has all come from the hub.
    fn can_open(&self) -> bool {
        self.shell_here.load(Ordering::SeqCst) && self.queue_settings().is_some()
    }

    /// A call into the hub. No answer is `Unavailable`; the hub's refusal keeps its words.
    pub(super) async fn ask<T: DeserializeOwned>(
        &self,
        method: &str,
        params: Value,
    ) -> villa::Result<T> {
        let gone = || villa::Error::unavailable("the hub does not answer");
        let link = self.link.get().ok_or_else(gone)?;
        let asked = link.call(method, params, None).map_err(|_| gone())?;
        let answer = asked
            .await
            .map_err(|_| gone())?
            .map_err(leidangr::port::villa_of)?;
        serde_json::from_value(answer.result).map_err(|e| villa::Error::internal(e.to_string()))
    }

    /// [`Inner::ask`] for a question that only reads: it has a bound.
    pub(super) async fn read<T: DeserializeOwned>(
        &self,
        method: &str,
        params: Value,
    ) -> villa::Result<T> {
        // timer: deadline — a hub that lives and does not answer sends no event
        let asked = self.ask(method, params);
        let answer = match crate::clock::timeout(super::ANSWER_WITHIN, asked).await {
            Ok(answered) => answered?,
            Err(_elapsed) => return Err(villa::Error::timeout("the hub did not answer in time")),
        };
        Ok(answer)
    }

    /// The settings are DATA from now on; DATA that does not read changes nothing, and `status` says so.
    fn settings(&self, data: &Value) -> villa::Result<()> {
        let taken = self.take_settings(data);
        self.runner
            .settings_read(taken.as_ref().err().map(ToString::to_string));
        taken
    }

    fn take_settings(&self, data: &Value) -> villa::Result<()> {
        let view = Arc::new(View::new(data)?);
        let generation = view.generation();
        let queue = Arc::new(QueueSettings::read(&Views(Some(view.clone())))?);
        *self
            .queue_settings
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(queue);
        *self.view.write().unwrap_or_else(PoisonError::into_inner) = Some(view);
        self.generation.send_replace(generation);
        self.settings_changed();
        Ok(())
    }

    /// Puts the settings to work in a queue that is open; one that opens later reads them then.
    fn settings_changed(&self) {
        let Some(queue) = self.runner.queue() else {
            return;
        };
        queue.sizing_changed();
        let views = self.views();
        queue.send_modes_changed(move |project| {
            // a project whose own values do not read answers none: never the global value in its place
            let (value, seen) = views
                .view()
                .ok()?
                .effective("runners.send", Some(project))
                .ok()?;
            value.as_str().filter(|_| seen).and_then(SendMode::parse)
        });
    }

    /// The generation of the live jobs that the hub has once it takes what is told now.
    fn generation(&self) -> u64 {
        self.link
            .get()
            .map_or(0, |link| self.told.sync(link, &self.runner))
    }

    pub(super) fn views(&self) -> Views {
        Views(
            self.view
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
        )
    }

    /// The queue's settings as they came last; none before the first.
    fn queue_settings(&self) -> Option<Arc<QueueSettings>> {
        self.queue_settings
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Ends when the view is of generation GENERATION or later: a bound that passes is no answer.
    pub(super) async fn arrived(&self, generation: u64) -> villa::Result<()> {
        let mut seen = self.generation.subscribe();
        let wait = seen.wait_for(|g| *g >= generation);
        match crate::clock::timeout(super::GENERATION_WITHIN, wait).await {
            Ok(Ok(_)) => {}
            Ok(Err(_)) => return Err(villa::Error::unavailable("the settings have no sender")),
            Err(_elapsed) => {
                return Err(villa::Error::timeout(
                    "the settings of the hub's answer have not arrived",
                ));
            }
        }
        Ok(())
    }

    /// The disk policy of a machine as the settings give it now: the parent from the user's values, and a child for
    /// each project that sets one. A project's values only lower what the parent keeps.
    pub(super) fn disk_policy(self: &Arc<Self>) -> leidangr::runners::disk::PolicyFn {
        let of = self.clone();
        Arc::new(move |machine, total, role| {
            let view = of
                .view
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            let Some(view) = view else {
                // no queue opens before the first view, and no view goes away
                return Default::default();
            };
            let projects: Vec<String> = view.stack().project_ids().into_iter().collect();
            policy_for(
                view.stack(),
                machine,
                total,
                role,
                OwnerCaps::default(),
                &projects,
            )
            .0
        })
    }

    /// Opens the runner over the hooks, once.
    async fn open(self: &Arc<Self>) -> villa::Result<()> {
        // a runner that is down stays down: its rows say why, and the service stays up to answer them
        if self.runner.is_open() || self.runner.down().is_some() {
            return Ok(());
        }
        let set = self
            .queue_settings()
            .ok_or_else(|| villa::Error::unavailable("no settings have come from the hub yet"))?;
        // this machine's pause and switches are its runner record's: they are in force before the queue opens, and a
        // record that is not read leaves the machine closed
        #[cfg(all(unix, not(target_os = "android")))]
        let local = {
            let link = self
                .link
                .get()
                .cloned()
                .ok_or_else(|| villa::Error::unavailable("the hub does not answer"))?;
            match leidangr::runners::registry::local_record_in(&super::Records(link)).await {
                Ok(local) => local,
                // the hub's refusal is not this process's fault (a `work.db` that it refuses), so it is no end of the
                // service: the machine stays closed, `status` says why, and the next call tries again
                Err(e) => {
                    tracing::warn!("runners: the queue is not opened: {e}");
                    self.runner.not_opened(Some(e.to_string()));
                    return Ok(());
                }
            }
        };
        self.runner.not_opened(None);
        // `debug stacks` and `status` of this process read its queue from here on
        let of = Arc::downgrade(self);
        vaka::stacks::set_queue(Arc::new(move || {
            Some(Arc::new(DumpedQueue(of.upgrade()?.runner.queue()?)))
        }));
        let inner = self.clone();
        let confirm_ends = super::check_ends::confirm(self);
        crate::clock::blocking(move |b| {
            // each read takes the settings as they are then
            let of = inner.clone();
            let memory = set.job_memory.clone();
            let now = move || of.queue_settings().unwrap_or_else(|| set.clone());
            let wait_limit = now.clone();
            let quiet_minutes = now.clone();
            let manifests_per_key = now.clone();
            let retention = now.clone();
            #[cfg(all(unix, not(target_os = "android")))]
            let history = inner.link.get().cloned().map(|link| {
                Arc::new(super::history::History::new(link)) as Arc<dyn ReturnedHistory>
            });
            #[cfg(not(all(unix, not(target_os = "android"))))]
            let history = None;
            // every field is named: a new hook does not build before this process has said what it is here
            let store = match inner.stores.to_open(b, Kind::Jobs) {
                Ok(store) => store,
                Err(e) => return inner.runner.set_down(e.message().to_string()),
            };
            let base = Hooks::on(
                b,
                store,
                inner.stores.must_exist(runstav::stores::Kind::Jobs),
            );
            let hooks = Hooks {
                store: base.store,
                store_must_exist: base.store_must_exist,
                confirm_ends: Some(confirm_ends),
                work: Some(inner.clone() as Arc<dyn Work>),
                events: Some(inner.clone() as Arc<dyn Events>),
                sessions: Some(inner.clone() as Arc<dyn SessionMachines>),
                bundles: Some(crate::runners::methods::bundles(b)),
                keys: inner.keys.clone(),
                log_watch: Some(Arc::new(crate::exec::log_watch::watch)),
                memory,
                nevers: Some(inner.nevers.clone()),
                shell_env: inner.shell.clone(),
                key_envs: {
                    let key_envs = inner.key_envs.clone();
                    Arc::new(move || {
                        key_envs
                            .read()
                            .unwrap_or_else(PoisonError::into_inner)
                            .clone()
                    })
                },
                projects: Some(Arc::new(super::projects::HubProjects(inner.clone()))),
                cards: Some(Arc::new(super::cards::HubCards(inner.clone()))),
                #[cfg(all(unix, not(target_os = "android")))]
                local,
                wait_limit: Some(Arc::new(move || wait_limit().wait_limit)),
                quiet_minutes: Some(Arc::new(move || quiet_minutes().quiet_minutes)),
                manifests_per_key: Some(Arc::new(move || manifests_per_key().manifests_per_key)),
                retention: Some(Arc::new(move || retention().retention)),
                sizing: Some(Arc::new(move || now().sizing.clone())),
                history,
                // the queue's own end: the process exits with `FORCED_EXIT`, the hub starts it again and says why
                forced_end: None,
                // the disks of this process's own stores
                disks: base.disks,
                systemd: base.systemd,
                podman: base.podman,
                px_dir: base.px_dir,
                key_bin: base.key_bin,
                admission: base.admission,
                guard_slice: base.guard_slice,
                guard_read: base.guard_read,
                scope_of: base.scope_of,
                doubles: base.doubles,
            };
            // test-hooks: admission by this many slots, as the hub's composition takes it
            #[cfg(feature = "test-hooks")]
            let hooks = {
                let mut hooks = hooks;
                if let Some(n) = stig::var("DRGNX_TEST_JOB_SLOTS").and_then(|n| n.parse().ok()) {
                    hooks.admission = leidangr::runners::local::Admission::Fixed(n);
                }
                hooks
            };
            inner.runner.open(b, inner.exec_root.clone(), hooks);
        })
        .await
        .map_err(|e| villa::Error::internal(e.to_string()))?;
        // a store that did not open is a state of the runner, not a failed start: no registry and no disk sources
        if self.runner.down().is_some() {
            return Ok(());
        }
        // before the registry: a queue with no policy source takes the defaults
        if let Some(queue) = self.runner.queue() {
            queue.set_disk_policy(self.disk_policy());
        }
        self.add_hub_sources();
        // a queue that goes down commits nothing more: the hub is told at that event
        if let Some(queue) = self.runner.queue() {
            let mut down = queue.down_watch();
            let inner = self.clone();
            crate::clock::spawn_in(&self.tree, "runners:down", async move {
                if down.wait_for(|down| *down).await.is_ok() {
                    inner.generation();
                }
            });
        }
        // what a networked job's proxy treats as this machine: the hub binds no TCP listener, so these watches are
        // the whole of it
        let inner = self.clone();
        crate::clock::blocking(move |b| inner.nevers.start(b, &inner.tree))
            .await
            .map_err(|e| villa::Error::internal(e.to_string()))?;
        #[cfg(all(unix, not(target_os = "android")))]
        self.open_registry().await?;
        Ok(())
    }

    /// The hub's disk sources join the service's disk engine, each one asking the hub.
    fn add_hub_sources(self: &Arc<Self>) {
        let Some(queue) = self.runner.queue() else {
            return;
        };
        let runtime = tokio::runtime::Handle::current();
        for source in super::disk::HubSource::all(self, &runtime) {
            queue.add_disk_source(Arc::new(source));
        }
    }

    /// The registry over the hub's records, and its links to the runners, in the background: an unreachable runner
    /// delays nothing.
    #[cfg(all(unix, not(target_os = "android")))]
    async fn open_registry(self: &Arc<Self>) -> villa::Result<()> {
        use leidangr::runners::registry::{Cfg, Registry};
        let (Some(link), Some(queue)) = (self.link.get().cloned(), self.runner.queue()) else {
            return Err(villa::Error::unavailable("the runners' queue did not open"));
        };
        if self.registry.get().is_some() {
            return Ok(());
        }
        let inner = self.clone();
        #[cfg(feature = "test-hooks")]
        let played = self.played.get().cloned();
        let registry = crate::clock::blocking(move |b| {
            let runtime_dir = crate::runners::methods::link_dir(
                b,
                stig::var_os(stig::SYSTEM_RUNTIME_VAR).map(PathBuf::from),
            )
            .map_err(|e| villa::Error::internal(e.message))?;
            let images = inner.clone();
            let toolchains = inner.clone();
            let ssh = crate::runners::transport::OpensshTransport::new(runtime_dir.clone());
            let transport: Arc<dyn crate::runners::transport::Transport> = Arc::new(ssh);
            #[cfg(feature = "test-hooks")]
            let transport = match played {
                Some(dir) => Arc::new(crate::runners::played::Played::new(dir)),
                None => transport,
            };
            // the reserve for the user is the hub's setting: one call writes it, and its new value is here before the
            // answer
            let owner = inner.clone();
            let writer: leidangr::runners::registry::ReserveWriter =
                Arc::new(move |machine, edit| {
                    let inner = owner.clone();
                    Box::pin(async move {
                        let asked = serde_json::json!(port::ReserveWrite { machine, edit });
                        let generation: u64 = inner.ask(port::hub::RESERVE_WRITE, asked).await?;
                        inner.arrived(generation).await
                    })
                });
            let registry = Registry::new(Cfg {
                transport,
                store: Arc::new(super::Records(link)),
                queue,
                hub_id: "hub".into(),
                hub_boot_id: crate::runners::methods::hub_boot_id(b),
                runtime_dir,
                bundles: crate::runners::methods::bundles(b),
                bundle_foreign: crate::update::manifest::own_bundle_reason(b),
                images: Arc::new(move || {
                    images
                        .queue_settings()
                        .and_then(|set| set.image.clone())
                        .into_iter()
                        .collect()
                }),
                toolchains: Arc::new(move || {
                    toolchains
                        .queue_settings()
                        .map(|set| set.mac_toolchains.clone())
                        .unwrap_or_default()
                }),
            });
            Ok::<_, villa::Error>(registry.with_reserve_writer(writer))
        })
        .await
        .map_err(|e| villa::Error::internal(e.to_string()))??;
        let registry = self.registry.get_or_init(|| Arc::new(registry)).clone();
        registry.start(&self.tree);
        let inner = self.clone();
        crate::clock::spawn_in(&self.tree, "runners:connect", async move {
            #[cfg(feature = "test-hooks")]
            if let Some(dir) = inner.played.get() {
                registry.seed_played(dir).await;
            }
            registry.connect_all().await;
            leidangr::runners::methods::changed(&*inner).await;
            // the service holds the links, so it dials a lost one again
            registry
                .redial_lost(inner.nevers.host_addrs.subscribe())
                .await;
        });
        Ok(())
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
        Box::pin(self.read(hub::SESSIONS_READ, Value::Null))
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

impl Inner {
    /// The hub's sealed start ([`calls::START_SEALED`]), made by CALLER as its call HANDLE: one job for one request.
    async fn sealed_start(
        &self,
        handle: port::Handle,
        params: Value,
        caller: LinkCaller,
    ) -> Result<Served, wire::Error> {
        let asked: calls::SealedStart = serde_json::from_value(params)
            .map_err(|e| wire::Error::new(ErrorCode::InvalidParams, e.to_string()))?;
        let gate = SealedRun {
            tree: asked.tree,
            label: asked.label,
            request: Some(asked.req),
        };
        // boxed: the start holds a whole job across its awaits
        let started = Box::pin(start_as(
            self,
            &handle,
            &caller_of(caller),
            asked.params,
            Some(&gate),
        ))
        .await?;
        Ok(Served {
            result: serde_json::to_value(started).map_err(internal)?,
            ignored: Vec::new(),
            generation: self.generation(),
        })
    }

    /// The debug job that the hub asked for in its call HANDLE, made by CALLER.
    async fn debug_start(
        &self,
        handle: port::Handle,
        params: Value,
        caller: LinkCaller,
    ) -> Result<Served, wire::Error> {
        let asked: calls::DebugStart = serde_json::from_value(params)
            .map_err(|e| wire::Error::new(ErrorCode::InvalidParams, e.to_string()))?;
        // boxed: the start holds a whole check across its awaits
        let started = Box::pin(leidangr::exec::debug::start(
            self,
            &handle,
            &caller_of(caller),
            asked,
        ))
        .await?;
        Ok(Served {
            result: serde_json::to_value(started).map_err(internal)?,
            ignored: Vec::new(),
            generation: self.generation(),
        })
    }

    /// A row that the hub forwarded as its call HANDLE, made by CALLER.
    async fn row(
        &self,
        handle: port::Handle,
        method: &str,
        params: &Value,
        caller: LinkCaller,
    ) -> Result<Served, wire::Error> {
        let no_row = || {
            wire::Error::new(
                ErrorCode::NoMethod,
                format!("the jobs service takes no such call: {method}"),
            )
        };
        let row = runstav::registry::find(method).ok_or_else(no_row)?;
        let (params, ignored) = (row.decode)(params)?;
        let caller = caller_of(caller);
        let result = leidangr::rows::serve(self, &handle, &caller, params)
            .await
            .ok_or_else(no_row)??;
        Ok(Served {
            result,
            ignored,
            generation: self.generation(),
        })
    }
}

fn caller_of(caller: LinkCaller) -> stofn::caller::Caller {
    stofn::caller::Caller {
        class: caller.class,
        sid: caller.sid,
        job: caller.job,
        conn_id: caller.conn_id,
    }
}

impl Handler for Jobs {
    fn call(
        self: Arc<Self>,
        method: String,
        params: Value,
        caller: Option<LinkCaller>,
    ) -> Boxed<'static, Result<Served, wire::Error>> {
        self.forwarded(0, method, params, caller)
    }

    fn forwarded(
        self: Arc<Self>,
        id: u64,
        method: String,
        params: Value,
        caller: Option<LinkCaller>,
    ) -> Boxed<'static, Result<Served, wire::Error>> {
        let inner = self.0.clone();
        // taken here, in the order of the lines, so a close that comes next finds it
        let open = caller.as_ref().map(|c| inner.call_of(c.conn_id));
        Box::pin(async move {
            let _open = open;
            inner.try_again().await.map_err(internal)?;
            // the hub's own start of a sealed job has its caller, and is no row of a client
            if method == calls::START_SEALED
                && let Some(caller) = caller.clone()
            {
                return inner.sealed_start(id, params, caller).await;
            }
            if method == calls::DEBUG_START
                && let Some(caller) = caller.clone()
            {
                return inner.debug_start(id, params, caller).await;
            }
            if let Some(caller) = caller {
                return inner.row(id, &method, &params, caller).await;
            }
            // the hub's own questions about the jobs; one that only tells needs no answer of its own
            if let Some(answered) =
                leidangr::port_serve::serve(&inner.runner, &method, params.clone()).await
            {
                return Ok(Served {
                    result: answered?,
                    ignored: Vec::new(),
                    generation: inner.generation(),
                });
            }
            let result = match method.as_str() {
                #[cfg(feature = "test-hooks")]
                super::TEST_RUNNER_LINE => {
                    let text = params.as_str().unwrap_or_default();
                    Value::Bool(inner.runner.line_from_local_runner(text).await)
                }
                #[cfg(feature = "test-hooks")]
                super::TEST_RUNNER_REST => Value::Bool(inner.runner.local_runner_rests().await),
                #[cfg(feature = "test-hooks")]
                crate::conn::hold_fsync::IN_SERVICE => match inner.runner.disks() {
                    Some(disks) => crate::conn::hold_fsync::on(&disks, &params),
                    None => return Err(internal("the queue is not open: it has no store")),
                },
                SETTINGS => {
                    inner.settings(&params).map_err(internal)?;
                    if inner.can_open() {
                        inner.open().await.map_err(internal)?;
                    }
                    Value::Bool(true)
                }
                port::SHELL_ENV => {
                    inner.shell_env(&params).map_err(internal)?;
                    if inner.can_open() {
                        inner.open().await.map_err(internal)?;
                    }
                    Value::Bool(true)
                }
                port::KEY_NAMES => {
                    inner.key_names(&params).map_err(internal)?;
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
                generation: inner.generation(),
            })
        })
    }

    fn linked(&self, link: Arc<Link>) {
        if self.0.link.set(link.clone()).is_err() {
            tracing::warn!("the jobs service was linked two times");
            return;
        }
        self.0.link_keys(&link);
        let bus = self.0.bus.clone();
        let wire = Line(link.clone());
        crate::clock::spawn_in(&self.0.tree, "runners:stores", async move {
            muninn::far::tell_stores(&bus, &[], &wire).await;
        });
        // the ends are taken now, before the queue opens
        let ends = self.0.runner.subscribe();
        let following = live::follow(self.0.clone(), link, ends);
        crate::clock::spawn_in(&self.0.tree, "runners:live", following);
    }

    fn event(&self, event: &str, data: Value) {
        let taken = match event {
            SETTINGS => self.0.settings(&data),
            port::KEY_NAMES => self.0.key_names(&data),
            port::SHELL_ENV => self.0.shell_env(&data),
            port::hub_events::CARD_CHANGED => self.0.card_changed(&data),
            hub_events::CONN_CLOSED => serde_json::from_value(data)
                .map(|closed: port::ConnClosed| self.0.conn_closed(closed.conn))
                .map_err(|e| villa::Error::invalid(e.to_string())),
            _ => return,
        };
        if let Err(e) = taken {
            tracing::warn!("{event}: {e}");
        }
    }

    fn ended(&self) -> bool {
        self.0.keys.leases(Leases::unlinked);
        // no environment of a hub that is gone stays here
        self.0.shell.replace(Vec::new());
        false
    }

    fn prepare_stop(self: Arc<Self>) -> Boxed<'static, ()> {
        let inner = self.0.clone();
        Box::pin(async move {
            // the registry's links and the telling of the stores first, then the runner
            inner.tree.stop(&saman::Cancel::new()).await;
            inner.runner.prepare_stop().await;
            inner.keys.leases(Leases::unlinked);
        })
    }
}
