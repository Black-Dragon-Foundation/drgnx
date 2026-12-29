//! Jobs: the execution layer lives in `leidangr` (`leidangr::exec`); this module re-exports it, so every
//! `crate::exec::…` path still holds.  What stays in the hub: the `exec/*` method handlers below (they read the front:
//! its settings, its sessions' worktrees, the matrix), [`check`] (`jobs check`) and [`hostcards`] (the hub's half of
//! a session's networked job's host-port cards; the loop is `leidangr::exec::hostgrants`).

pub use leidangr::exec::*;

pub(crate) mod hostcards;
pub(crate) mod log_watch;

use crate::front::Front;
use hattr::host::Boxed;
use runstav::methods::exec::{StartParams, Started};
use runstav::wire::{Error, ErrorCode};
use std::path::Path;
use std::sync::Arc;

/// Open the runner now (at the hub's start, from the front's folders, store and subscribers), so the jobs a hub before
/// this one left running are watched again and their ends reach the sessions that started them. The one place the
/// runner opens: a call before it is answered "not open yet", never opened on first use.
pub fn ensure_open(b: &saman::Blocking, f: &Front, local: LocalRecord) {
    if let Err(e) = open(b, f, local) {
        tracing::warn!("jobs not re-attached: {}", e.message);
    }
}

/// This machine's runner record (its pause and switches), read before the runner opens ([`local_record`]).
#[cfg(all(unix, not(target_os = "android")))]
pub type LocalRecord = Option<leidangr::runners::registry::Record>;
#[cfg(not(all(unix, not(target_os = "android"))))]
pub type LocalRecord = ();

/// This machine's runner record as the registry keeps it (none: the user set nothing on it, or it can't be read, which
/// is logged): what the runner's local machine is given before its queue opens.
#[cfg(all(unix, not(target_os = "android")))]
pub async fn local_record(f: &Front) -> LocalRecord {
    let store = leidangr::runners::registry::UrdrStore(f.writer.db.clone());
    match leidangr::runners::registry::local_record_in(&store).await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("runners: this machine's record is unreadable: {e}");
            None
        }
    }
}

#[cfg(not(all(unix, not(target_os = "android"))))]
pub async fn local_record(_: &Front) -> LocalRecord {}

/// Where a runner's returned changes are recorded ([`Hooks::history`]): an applied patch is one take of the streams.
pub(crate) struct Histories {
    /// The tools' view of the hub: the front, whose streams hold the takes and the revert a returned patch is kept on.
    pub(crate) tools: Arc<crate::coord::ToolHub>,
}

impl Histories {
    fn front(&self) -> Option<Arc<Front>> {
        self.tools.front.get().and_then(std::sync::Weak::upgrade)
    }
}

impl ReturnedHistory for Histories {
    fn record(
        &self,
        b: &saman::Blocking,
        tree: &Path,
        writes: &crate::runners::returned::Writes,
        session: Option<&str>,
        runner: &str,
        _at: f64,
    ) -> Result<(), crate::runners::returned::Unrecorded> {
        // a tree the streams do not follow has nothing to record
        let Some(svc) = self.front().and_then(|f| laekr::streams::service_of(&f)) else {
            return Ok(());
        };
        // the branch that `HEAD` names now: a `git switch` since the editor opened the tree is followed
        let Some(branch) =
            laekr::streams::sessions::head_branch(b, tree).or_else(|| svc.opened_branch(tree))
        else {
            return Ok(());
        };
        let branch = laekr::streams::sessions::repo_branch(b, tree, &branch);
        let (root, writes) = (tree.to_path_buf(), writes.to_vec());
        let (session, runner) = (session.map(str::to_owned), runner.to_owned());
        if let Err(e) = svc.read_journals(b) {
            tracing::warn!("the typing before a returned patch is not taken: {e}");
        }
        svc.call_sync(b, move |b, st| {
            laekr::streams::returned::record_returned(
                b,
                st,
                &branch,
                &root,
                &writes,
                session.as_deref(),
                &runner,
            )
        })
        .and_then(|r| r)
        .map(|_| ())
        .map_err(|e| crate::runners::returned::Unrecorded::Failed(e.to_string()))
    }

    fn patch_returned(&self, b: &saman::Blocking, sid: &str, job: &str) -> bool {
        self.front()
            .is_some_and(|f| laekr::undo::revert::patch_returned(b, &f, sid, job))
    }
}

/// The hub's work graph as the jobs write it ([`Work`]).
pub(crate) struct Records(pub(crate) crate::coord::Writer);

impl Work for Records {
    fn started(&self, new: norn::write::exec::ExecNew) -> Boxed<'_, villa::Result<String>> {
        Box::pin(async move {
            let meta = urdr::graph::TxMeta::new("hub", urdr::graph::Class::System, "exec/start");
            let written = self
                .0
                .db
                .write(meta, move |tx| norn::write::exec::create(tx, new));
            written
                .await
                .map_err(|e| villa::Error::internal(e.to_string()))
        })
    }

    fn ended(
        &self,
        entity: String,
        end: norn::write::exec::ExecEnd,
    ) -> Boxed<'_, villa::Result<()>> {
        Box::pin(async move {
            let meta = urdr::graph::TxMeta::new("hub", urdr::graph::Class::System, "exec/end");
            let written = self
                .0
                .db
                .write(meta, move |tx| norn::write::exec::finish(tx, &entity, end));
            written
                .await
                .map_err(|e| villa::Error::internal(e.to_string()))
        })
    }
}

/// The jobs' events, to the user's connections ([`Events`]).
struct Told(Arc<crate::settings::agents::Editors>);

impl Events for Told {
    fn broadcast(&self, event: &str, data: serde_json::Value) {
        self.0.broadcast(event, data);
    }
}

/// The sessions' store, for the machine a session is moved to ([`SessionMachines`]).
pub(crate) struct Sessions {
    pub(crate) db: urdr::Handle,
    pub(crate) shots: crate::clock::Shots,
}

impl SessionMachines for Sessions {
    fn read(&self) -> Boxed<'_, villa::Result<Vec<(String, String)>>> {
        Box::pin(async move {
            let rows = self.db.read(|c| {
                let mut st =
                    c.prepare("select sid, machine from asession where machine is not null")?;
                let rows = st
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            });
            rows.await
                .map_err(|e| villa::Error::internal(e.to_string()))
        })
    }

    fn keep(&self, sid: &str, machine: &str) {
        let (db, sid, machine) = (self.db.clone(), sid.to_owned(), machine.to_owned());
        self.shots.spawn("exec:keep-machine", async move {
            if let Err(e) = einherjar::session::store::set_machine(&db, &sid, &machine).await {
                tracing::warn!(sid, "the session's machine is not kept: {e}");
            }
        });
    }
}

/// The hub's half of the host-port cards of its sessions' jobs.
pub(crate) fn card_hub(f: &Front) -> hostcards::Hub {
    hostcards::Hub {
        settings: f.settings.clone(),
        writer: f.writer.clone(),
        gate: f.core.matrix.clone(),
        // read when the job starts, through the front the tools hold (it outlives the runner's hooks)
        session: {
            let tools = f.tool_hub.clone();
            Arc::new(move |sid: &str| {
                let f = tools.front.get()?.upgrade()?;
                // an MCP session's columns are not held: the default (no role); browser.private asks anyway
                let who = f.core.agents.who(sid).unwrap_or_default();
                Some((
                    who,
                    crate::matrix_gate::ActionCtx::of_session(&f.core.runs.scopes(), sid),
                ))
            })
        },
    }
}

/// The stores of F's hub: the server names them before it serves.
#[cfg(not(test))]
fn stores_of<'a>(f: &'a Front, _hub: &Path) -> Result<&'a runstav::stores::Stores, Error> {
    let why = "exec: the stores are not named yet";
    f.stores
        .get()
        .ok_or_else(|| error(ErrorCode::Internal, why))
}

/// The stores of a test's front F: in its folder HUB when it named none.
#[cfg(test)]
fn stores_of<'a>(f: &'a Front, hub: &Path) -> Result<&'a runstav::stores::Stores, Error> {
    Ok(f.stores.get_or_init(|| runstav::stores::Stores::under(hub)))
}

/// Opens the runner from the front's folders, store and subscribers ([`ensure_open`]); an open runner is kept.
fn open<'a>(b: &saman::Blocking, f: &'a Front, local: LocalRecord) -> Result<&'a Runner, Error> {
    let r = &f.core.exec;
    if !r.is_open() {
        let dirs = f
            .dirs
            .get()
            .ok_or_else(|| error(ErrorCode::Internal, "exec: the store is not open yet"))?;
        let stores = stores_of(f, &dirs.hub)?;
        let store = stores
            .to_open(b, runstav::stores::Kind::Jobs)
            .map_err(|e| error(ErrorCode::Internal, e.message()))?;
        let settings = f.settings.clone();
        let cards = card_hub(f);
        let mut hooks = Hooks {
            projects: Some(Arc::new(norn::project::Door::new(f.writer.db.clone()))),
            work: Some(Arc::new(Records(f.writer.clone()))),
            events: Some(Arc::new(Told(f.editors.clone()))),
            shell_env: f.shell_env.clone(),
            nevers: Some(f.browser_nevers.clone()),
            cards: Some(Arc::new(cards)),
            // read at each start, so a provider added since is left out too (as `Front::provider_key_envs`)
            key_envs: Arc::new(move || {
                crate::settings::providers::effective(
                    &crate::settings::defaults().presets,
                    &settings.current().loaded.values.ai_providers,
                )
                .into_iter()
                .filter_map(|p| p.key_env.clone())
                .collect()
            }),
            // the in-process runner's `serve` is installed from the hub's built bundles
            bundles: Some(crate::runners::methods::bundles(b)),
            log_watch: Some(Arc::new(log_watch::watch)),
            // the job store's urdr store joins the hub's disks, so a disk's pressure is one state for every store on it
            disks: f.search.disks(),
            ..Hooks::on(b, store, stores.must_exist(runstav::stores::Kind::Jobs))
        };
        if let Some((serde_json::Value::String(m), _)) =
            f.settings.effective("agents.job-memory", None)
        {
            hooks.memory = m;
        }
        hooks.sessions = f.core.agents.db().cloned().map(|db| {
            // one owner of the hub's tree for every write, ended before the store's thread: none queues behind its stop
            let shots = crate::clock::Shots::new(&f.tree, "exec:keep-machine");
            Arc::new(Sessions { db, shots }) as Arc<dyn SessionMachines>
        });
        // read at each of the queue's transitions, so a change applies to the next wait at once
        let settings = f.settings.clone();
        hooks.wait_limit = Some(Arc::new(move || {
            settings.current().loaded.values.jobs_wait_limit
        }));
        let settings = f.settings.clone();
        hooks.quiet_minutes = Some(Arc::new(move || {
            settings.current().loaded.values.jobs_quiet_minutes
        }));
        let settings = f.settings.clone();
        hooks.manifests_per_key = Some(Arc::new(move || {
            settings.current().loaded.values.jobs_manifests_per_key
        }));
        // read at each run of the store's retention, so a change applies at the next run
        let settings = f.settings.clone();
        hooks.retention = Some(Arc::new(move || {
            let r = settings.current().loaded.values.retention;
            leidangr::runners::job::retention::Bounds {
                ended_days: r.jobs_ended_days,
                outbox_days: r.outbox_days,
                req_days: r.req_days,
                job_check_days: r.job_check_days,
                disk_evictions_days: r.disk_evictions_days,
                disk_evictions_rows: r.disk_evictions_rows,
                graph_event_days: r.graph_event_days,
            }
        }));
        let settings = f.settings.clone();
        hooks.sizing = Some(Arc::new(move || {
            settings.current().loaded.values.jobs_sizing.clone()
        }));
        // this machine's pause and switches are its runner record's: its runner hears them before the queue opens
        #[cfg(all(unix, not(target_os = "android")))]
        {
            hooks.local = local;
        }
        #[cfg(not(all(unix, not(target_os = "android"))))]
        let () = local;
        hooks.history = Some(Arc::new(Histories {
            tools: f.tool_hub.clone(),
        }));
        // `jobs.db`'s writer stuck past its close's bound: the control thread's forced end, with the stall record
        let stop = f.stop_request();
        hooks.forced_end = Some(Arc::new(move |state| {
            stop.force(format!("jobs.db's writer: {state:?}"));
        }));
        // test-hooks: admission by this many slots (the fixed-slot path a macOS hub takes; 0: nothing is admitted)
        #[cfg(feature = "test-hooks")]
        if let Some(n) = stig::var("DRGNX_TEST_JOB_SLOTS").and_then(|n| n.parse().ok()) {
            hooks.admission = crate::runners::local::Admission::Fixed(n);
        }
        // the job keys are the hub's: their events go to the user's connections, their audit to the graph
        crate::runners_port::keys::wire(f);
        hooks.keys = f.core.job_keys.clone();
        // the open's restore asks the kernel about each job's process in jobs.db: it adopts or ends each (store batch 6d)
        r.open(b, dirs.hub.join("exec"), hooks);
    }
    Ok(r)
}

pub use stjorn::host::Sealed;

/// `exec/start` of the sealed job S, made by the hub (P names no priority, keys or network).
pub async fn start_sealed(f: &Front, s: &Sealed, mut p: StartParams) -> Result<Started, Error> {
    // a runner elsewhere would not run it in this sandbox
    p.local_only = Some(true);
    let user = crate::runner::user();
    let call = crate::call::Open::new(&user);
    let gate = SealedRun {
        tree: s.tree.clone(),
        label: s.label.clone(),
        // a call in this process: its answer is not lost, so nothing asks it again
        request: None,
    };
    start_as(f, &call, &user, p, Some(&gate)).await
}

#[cfg(test)]
mod port_tests;
#[cfg(test)]
mod tests;
