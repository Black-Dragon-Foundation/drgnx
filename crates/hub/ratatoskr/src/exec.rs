//! Jobs: the execution layer lives in `leidangr` (`leidangr::exec`); this module re-exports it, so every
//! `crate::exec::…` path still holds.  What stays in the hub: the `exec/*` method handlers below (they read the front:
//! its settings, its sessions' worktrees, the matrix), [`check`] (`jobs check`) and [`hostgrants`] (a session's
//! networked job's host-port cards).

pub use leidangr::exec::*;

pub mod check;
pub(crate) mod hostgrants;
pub(crate) mod log_watch;

use crate::dispatch::Caller;
use crate::front::Front;
use crate::runners::projects::Projects;
use crate::runners::queue::{self, Machine, Placement, Queue};
use runstav::methods::exec::{
    ById, ExecKind, ExecRow, ExecStatus, Jobs, LIST_DEFAULT_LIMIT, LIST_MAX_LIMIT, ListParams,
    LogParams, LogSlice, StartParams, Started,
};
use runstav::page::{Page, page_vec};
use runstav::wire::{Error, ErrorCode};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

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

/// The queue of every machine (the runner opened at the hub's start, [`ensure_open`]).
pub fn queue(f: &Front) -> Result<Arc<Queue>, Error> {
    runner(f)?
        .queue()
        .ok_or_else(|| error(ErrorCode::Internal, "exec: the queue is not open yet"))
}

/// The project registry (the runner opened at the hub's start, [`ensure_open`]).
pub async fn projects(f: &Front) -> Result<&Projects, Error> {
    runner(f)?
        .projects()
        .await
        .ok_or_else(|| error(ErrorCode::Internal, "exec: the jobs are not open yet"))
}

/// Where a runner's returned changes are recorded ([`Hooks::history`]): an applied patch is one take of the streams.
struct Histories {
    /// The tools' view of the hub: the front, whose streams hold the takes and the revert a returned patch is kept on.
    tools: Arc<crate::coord::ToolHub>,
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
    ) -> Result<(), String> {
        // a tree the streams do not follow has nothing to record
        let Some(svc) = self.front().and_then(|f| crate::streams::service_of(&f)) else {
            return Ok(());
        };
        let Some(branch) = svc
            .opened_branch(tree)
            .or_else(|| crate::streams::sessions::head_branch(b, tree))
        else {
            return Ok(());
        };
        let (root, writes) = (tree.to_path_buf(), writes.to_vec());
        let (session, runner) = (session.map(str::to_owned), runner.to_owned());
        svc.call_sync(b, move |b, st| {
            crate::streams::returned::record_returned(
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
        .map_err(|e| e.to_string())
    }

    fn patch_returned(&self, b: &saman::Blocking, sid: &str, job: &str) -> bool {
        self.front()
            .is_some_and(|f| crate::undo::revert::patch_returned(b, &f, sid, job))
    }
}

/// [`Hooks::cards`]' loop for job JOB of session SID (an `async fn`: the task it answers is itself awaitable).
async fn cards_loop(
    cards: hostgrants::Hub,
    job: String,
    sid: String,
    web: Arc<gleipnir::net::proxy::WebState>,
    events: tokio::sync::mpsc::Receiver<gleipnir::net::proxy::ProxyEvent>,
) -> crate::clock::Spawned<()> {
    hostgrants::start(cards, &job, &sid, web, events).await.0
}

/// The runner, once [`ensure_open`] has opened it.
fn runner(f: &Front) -> Result<&Runner, Error> {
    let r = &f.core.exec;
    if !r.is_open() {
        return Err(error(
            ErrorCode::Internal,
            "exec: the jobs are not open yet",
        ));
    }
    Ok(r)
}

/// Opens the runner from the front's folders, store and subscribers ([`ensure_open`]); an open runner is kept.
fn open<'a>(b: &saman::Blocking, f: &'a Front, local: LocalRecord) -> Result<&'a Runner, Error> {
    let r = &f.core.exec;
    if !r.is_open() {
        let dirs = f
            .dirs
            .get()
            .ok_or_else(|| error(ErrorCode::Internal, "exec: the store is not open yet"))?;
        let settings = f.settings.clone();
        let cards = hostgrants::Hub {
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
        };
        let mut hooks = Hooks {
            writer: Some(f.writer.clone()),
            editors: Some(f.editors.clone()),
            shell_env: f.shell_env.clone(),
            nevers: Some(f.browser_nevers.clone()),
            cards: Some(Arc::new(move |job: String, sid: String, web, events| {
                let cards = cards.clone();
                Box::pin(cards_loop(cards, job, sid, web, events))
            })),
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
            ..Hooks::new(b)
        };
        if let Some((serde_json::Value::String(m), _)) =
            f.settings.effective("agents.job-memory", None)
        {
            hooks.memory = m;
        }
        hooks.runtime = f.core.agents.db().cloned();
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
        r.open(b, dirs.hub.join("exec"), hooks);
        // the open adopted the jobs it could (each is registered again as the job store's group): a job row left by the
        // last hub that no live group of the job store matches is a process nobody will reap, and it ends now. A job
        // started since the open is a live group too, so its row is left alone
        if let Some(db) = f.core.agents.db().cloned() {
            let shots = crate::clock::Shots::new(&f.tree, "exec:end-unadopted");
            shots.spawn("exec:end-unadopted", async move {
                // asked per row, after the rows are read: a job started in between is live in the table by then
                if let Err(e) = crate::proc_record::end_unadopted_jobs(
                    &db,
                    std::sync::Arc::new(|b, p, s| {
                        draugr::groups::live_of(b, draugr::groups::Owner::JobStore)
                            .iter()
                            .any(|r| r.pid == Some(p) && r.start_time == Some(s))
                    }),
                )
                .await
                {
                    tracing::warn!("{e}");
                }
            });
        }
        // the job keys' events go to the user's connections, their audit to the graph
        if let Some(q) = r.queue() {
            let editors = f.editors.clone();
            q.keys()
                .set_tell(move |event, data| editors.broadcast(event, data));
            q.keys()
                .set_sink(crate::runners::keys::graph_sink(f.writer.db.clone()));
            // the machine a session is moved to is kept with its row, in the sessions' store
            if let Some(db) = f.core.agents.db().cloned() {
                // one owner of the hub's tree for every write, ended before the store's thread: none queues behind its stop
                let shots = crate::clock::Shots::new(&f.tree, "exec:keep-machine");
                q.keep_machines_with(Arc::new(move |sid: &str, machine: &str| {
                    let (db, sid, machine) = (db.clone(), sid.to_owned(), machine.to_owned());
                    shots.spawn("exec:keep-machine", async move {
                        if let Err(e) =
                            einherjar::session::store::set_machine(&db, &sid, &machine).await
                        {
                            tracing::warn!(sid, "the session's machine is not kept: {e}");
                        }
                    });
                }));
            }
        }
    }
    Ok(r)
}

/// Where the request asks its job to run, and what its project's settings and the starter's `machines` cell say.
async fn placement(
    f: &Front,
    c: &Caller,
    p: &Ask,
    m: Machine,
    runners: bool,
) -> Result<Placement, Error> {
    // the project's own value (the set the editor sent for it, under its id or slug), else the global one
    let projects = match p.cwd.clone() {
        // a git that cannot answer refuses the start: the global settings are never used in its project's place
        Some(at) => f
            .project_names(&at)
            .await
            .map_err(|e| error(ErrorCode::Internal, e.to_string()))?,
        None => vec![],
    };
    let setting = |name: &str| {
        projects
            .iter()
            .find_map(|pr| {
                f.settings
                    .effective(name, Some(pr))
                    .filter(|(_, seen)| *seen)
            })
            .or_else(|| f.settings.effective(name, None))
            .map(|(v, _)| v)
    };
    // a Mac job needs the Command Line Tools, the project's Homebrew packages and its toolchains; it can't run here,
    // so it is heavy
    let os = match p.os {
        Some(runstav::methods::exec::JobOs::Macos) => forseti::Os::Macos,
        _ => forseti::Os::Linux,
    };
    let features: Vec<String> = if os == forseti::Os::Macos {
        let list = |name: &str| {
            setting(name)
                .and_then(|v| serde_json::from_value::<Vec<String>>(v).ok())
                .unwrap_or_default()
        };
        std::iter::once("xcode-clt".to_string())
            .chain(
                list("runners.mac-tools")
                    .iter()
                    .map(|t| format!("brew:{t}")),
            )
            .chain(
                list("runners.mac-toolchains")
                    .iter()
                    .map(|t| format!("tool:{t}")),
            )
            .collect()
    } else {
        vec![]
    };
    // the features the request names (`jobs run --feature`): a machine without one never takes the job
    let features: Vec<String> = features
        .into_iter()
        .chain(p.features.iter().cloned())
        .collect();
    // the project's own file is read from disk: a project no session has served since the hub started has its choice too
    let in_file = match p.cwd.clone() {
        Some(at) => {
            let settings = f.settings.clone();
            crate::clock::blocking(move |b| settings.project_local_value(b, &at, "runners.send"))
                .await
                .ok()
                .flatten()
        }
        None => None,
    };
    let send = send::send_mode_from(in_file, setting("runners.send"));
    let image = setting("runners.image").and_then(|v| v.as_str().map(String::from));
    let weight = setting("runners.weight")
        .and_then(|v| v.as_f64())
        .unwrap_or(1.0);
    let visibility = setting("runners.project-visibility")
        .and_then(|v| v.as_str().map(crate::runners::sync::Visibility::parse))
        .unwrap_or_default();
    let shared_overlay = setting("runners.shared-overlay").and_then(|v| v.as_bool()) == Some(true);
    let origin_key = setting("runners.origin-key")
        .and_then(|v| v.as_str().map(String::from))
        .filter(|s| !s.is_empty());
    // the project's heavy patterns mark a job whose command line holds one; nothing else marks a job heavy
    let line = p.argv.join(" ");
    let marked = os == forseti::Os::Macos
        || setting("runners.heavy")
            .and_then(|v| serde_json::from_value::<Vec<String>>(v).ok())
            .unwrap_or_default()
            .iter()
            .any(|pat| !pat.is_empty() && line.contains(pat.as_str()));
    // the starter's `machines` cell: a session's job leaves this machine only on an Allow (an Ask keeps it here); the
    // user's always may. Asked only of a job that could leave at all, so a job that stays raises no card.
    let could_leave = runners
        && m != Machine::Local
        && !p.local_only
        && (send == queue::SendMode::All
            || (send == queue::SendMode::Heavy && (p.heavy || marked)));
    let machines_cell = match &c.sid {
        None => true,
        Some(_) if !could_leave => true,
        Some(sid) => {
            let cwd = p.cwd.clone().unwrap_or_default();
            matches!(
                decide_session_job(f, sid, &cwd, &p.argv, norn::matrix::Action::Machines).await,
                crate::matrix_gate::Gate::Allow
            )
        }
    };
    // the project's own `jobs.sizing` table, when its settings set one that differs from the global one: the queue lets it
    // make the rules safer and never looser
    let global_sizing = f.settings.effective("jobs.sizing", None).map(|(v, _)| v);
    let sizing = setting("jobs.sizing")
        .filter(|v| Some(v) != global_sizing.as_ref())
        .filter(|v| v.as_object().is_some_and(|o| !o.is_empty()));
    Ok(Placement {
        // a machine the user's connection named is theirs: the row says "pinned by you"
        by_user: c.sid.is_none() && m != Machine::Auto,
        moved_by: None,
        forced_by: None,
        restarts: Vec::new(),
        machine: m,
        heavy: p.heavy || marked,
        keys: p.keys.clone(),
        local_only: p.local_only,
        background: p.background,
        writes: p.writes.clone(),
        asked_priority: p.priority,
        send,
        machines_cell,
        image,
        weight,
        visibility,
        shared_overlay,
        origin_key,
        suite: p.rows.clone(),
        net_hosts: vec![],
        os,
        features,
        needs: p.needs.clone(),
        lane: lane_of(p)?,
        unregistered: None,
        pack_overlay: false,
        pack: None,
        arch: None,
        sizing,
        worktree: None,
        tag: None,
        try_first: None,
    })
}

/// The keys REQUESTED by name, when each is on the project's `runners.job-keys` list and, for a session's job,
/// the matrix's `job.keys` allows it (an Ask refuses the start with its card, as `code.edit`'s does).
async fn job_keys(f: &Front, c: &Caller, p: &Ask, cwd: &std::path::Path) -> Result<(), Error> {
    let names = &p.keys;
    if names.is_empty() {
        return Ok(());
    }
    let list = f
        .settings
        .effective("runners.job-keys", None)
        .and_then(|(v, _)| serde_json::from_value::<Vec<String>>(v).ok())
        .unwrap_or_default();
    crate::runners::keys::on_the_project_list(names, &list)
        .map_err(|why| error(ErrorCode::InvalidParams, format!("keys: {why}")))?;
    if let Some(sid) = &c.sid {
        gate_session_job(f, sid, cwd, &p.argv, norn::matrix::Action::JobKeys).await?;
    }
    Ok(())
}

/// A session's job runs commands in its worktree: the matrix's `code.edit` decides, as for the session's own tool
/// calls.  An ask is refused here with its card, so the agent tries again once the user said yes.
async fn gate_session_job(
    f: &Front,
    sid: &str,
    cwd: &std::path::Path,
    argv: &[String],
    action: norn::matrix::Action,
) -> Result<(), Error> {
    use crate::matrix_gate::Gate;
    match decide_session_job(f, sid, cwd, argv, action).await {
        Gate::Allow => Ok(()),
        Gate::Never(why) => Err(error(ErrorCode::NotAllowed, why)),
        Gate::Ask(card) => Err(error(
            ErrorCode::NotAllowed,
            format!("running this job needs the user's yes (matrix card {card})"),
        )),
    }
}

/// The matrix's verdict on ACTION for the job SID starts.
async fn decide_session_job(
    f: &Front,
    sid: &str,
    cwd: &std::path::Path,
    argv: &[String],
    action: norn::matrix::Action,
) -> crate::matrix_gate::Gate {
    use crate::matrix_gate::ActionCtx;
    let who = f.core.agents.who(sid).unwrap_or(norn::matrix::Who {
        role: Some(runstav::methods::matrix::Role::Worker),
        ..Default::default()
    });
    let command = argv.join(" ");
    let ctx = ActionCtx {
        facts: serde_json::from_value(
            serde_json::json!({"command": command, "paths": [cwd.to_string_lossy()]}),
        )
        .unwrap_or_default(),
        ..ActionCtx::of_session(&f.core.runs.scopes(), sid)
    };
    f.core
        .matrix
        .decide(&f.settings, &f.writer, who, action, ctx)
        .await
}

pub async fn start(f: &Front, c: &Caller, p: StartParams) -> Result<Started, Error> {
    // boxed: the start holds a whole job spec across its awaits, over the dispatch arm's bound (`agent_core::ARM_MAX`)
    Box::pin(start_as(f, c, p, None)).await
}

// a job the hub starts for a command it doesn't trust: in `stjorn::host` (the orchestration gates make it)
pub use stjorn::host::Sealed;

/// `exec/start` of the sealed job S, made by the hub (P names no priority, keys or network).
pub async fn start_sealed(f: &Front, s: &Sealed, mut p: StartParams) -> Result<Started, Error> {
    if s.label.is_empty()
        || !s
            .label
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(crate::agents::session::invalid(
            "label",
            "a sealed job's label: letters, digits, - and _",
        ));
    }
    // a runner elsewhere would not run it in this sandbox
    p.local_only = Some(true);
    start_as(f, &crate::runner::user(), p, Some(s)).await
}

async fn start_as(
    f: &Front,
    c: &Caller,
    p: StartParams,
    gate: Option<&Sealed>,
) -> Result<Started, Error> {
    // a session's start is on its way until it answers: the merge gates wait for the run it brings (`orch::gates`)
    let _starting = match (gate, &c.sid) {
        (None, Some(sid)) => f
            .core
            .agents
            .worktree(sid)
            .map(|wt| f.core.exec.starting(wt)),
        _ => None,
    };
    // `RATATOSKR_TEST_EXEC_START_HELD` (test-hooks): a session's start answers only after a merge gate has found it on
    // its way and waits for it, as a slow machine's does; held on that event, not on a clock, so load changes nothing
    #[cfg(feature = "test-hooks")]
    if c.sid.is_some() && gate.is_none() {
        static HELD: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *HELD.get_or_init(|| stig::var_os("RATATOSKR_TEST_EXEC_START_HELD").is_some()) {
            f.core.exec.held_start().await;
        }
    }
    // the hub sets an agent's job's priority; only the user's connections choose one
    if c.sid.is_some() && p.priority.is_some() {
        return Err(crate::agents::session::invalid(
            "priority",
            "only the user's connections set a job's priority (background lowers it)",
        ));
    }
    // an agent's job never changes the user's packages: the hub's rule, whatever the sandbox would let through (a
    // gate's run is an agent's command)
    if c.sid.is_some() || gate.is_some() {
        let argv: Vec<String> = p.argv.iter().map(|a| a.to_string()).collect();
        // nor pushes: a push goes through the session's shell tool, where the push gate and the matrix see it
        if crate::orch::push::parse(&argv.join(" ")) != crate::orch::push::Parsed::NotPush {
            return Err(error(
                ErrorCode::NotAllowed,
                "argv: a job never pushes; push from your shell tool, where the push gate judges each ref it sends",
            ));
        }
        if let Some(why) = packages::changes_packages(&argv) {
            return Err(error(
                ErrorCode::NotAllowed,
                format!(
                    "argv: {why} changes your packages: an agent's job never installs, updates or removes your packages (suggest one with extensions_suggest)"
                ),
            ));
        }
    }
    let r = runner(f)?;
    let q = r
        .open_queue()
        .map_err(|e| error(ErrorCode::Internal, e.message))?;
    let ask = Ask::from(&p);
    let machine = machine(&ask, &q).await?;
    let runners = q
        .runners()
        .await
        .map_err(|e| error(ErrorCode::Internal, e.to_string()))?
        > 0;
    let kind = match p.kind.unwrap_or(ExecKind::Other) {
        ExecKind::Cargo => CheckKind::Cargo,
        ExecKind::Ert => CheckKind::Ert,
        ExecKind::Other => CheckKind::Other,
        ExecKind::Container => CheckKind::Container,
        // refused at the registry's check (`exec/start` makes no input job)
        ExecKind::Input => CheckKind::Other,
    };
    let user = user_job(&c.sid, kind, &ask)?;
    // a provider's key variable is refused as a key-like name is (the registry's check knows only the names)
    let key_envs = f.provider_key_envs();
    if let Some(i) = user.env.iter().position(|(n, _)| key_envs.contains(n)) {
        return Err(crate::agents::session::invalid(
            &format!("env[{i}].name"),
            format!(
                "{} is a provider's key variable and is not passed to a job",
                user.env[i].0
            ),
        ));
    }
    let action = if kind == CheckKind::Container {
        norn::matrix::Action::JobContainer
    } else {
        norn::matrix::Action::CodeEdit
    };
    let cwd = p
        .cwd
        .as_ref()
        .map(|c| PathBuf::from(c.as_str()))
        .ok_or_else(|| error(ErrorCode::InvalidParams, "cwd: the folder the job runs in"))?;
    // A session's job works in the session's own worktree (or a folder inside it), whatever folder the request names.
    // A gate's run works in its detached tree.
    let worktree = match (gate, &c.sid) {
        (Some(g), _) => Some(g.tree.clone()),
        (None, Some(sid)) => Some(f.core.agents.worktree(sid).ok_or_else(|| {
            error(
                ErrorCode::NotAllowed,
                format!("session {sid} is not held by this hub"),
            )
        })?),
        (None, None) => None,
    };
    let cwd = match &worktree {
        Some(wt) => {
            let (cwd, wt) = (cwd.clone(), wt.clone());
            saman::blocking::FS
                .run("exec-confined", move |b| confined(b, &cwd, &wt))
                .await
                .map_err(|e| error(ErrorCode::Internal, e.to_string()))??
        }
        None => cwd,
    };
    // each phase's real time, logged when the start took over a second (macOS round 5: an agent's start took ~15 s,
    // and the review overtook it)
    let mut phases = Phases::new();
    if let Some(sid) = &c.sid {
        let argv: Vec<String> = p.argv.iter().map(|a| a.to_string()).collect();
        gate_session_job(f, sid, &cwd, &argv, action).await?;
        phases.end("matrix");
    }
    job_keys(f, c, &ask, &cwd).await?;
    phases.end("keys");
    // a confined user_u login can't run rootless podman: refused here, with the cause and an admin's fix
    let confined = if kind == CheckKind::Container {
        crate::clock::blocking(sleipnir::linux::confined::refusal)
            .await
            .unwrap_or(None)
    } else {
        None
    };
    if let Some(why) = confined {
        return Err(error(ErrorCode::NotAllowed, why));
    }
    // The Network cell: an Allow gives the job its proxy (never a network of its own), a Never leaves it with none, an
    // Ask refuses the start with the card (the matrix keeps one open card per question, so a start while it is open
    // finds it and makes no second).  A job the user starts has no cell: it gets the proxy only when it asks.
    let net = match (&c.sid, kind) {
        (Some(sid), CheckKind::Container) => {
            use crate::matrix_gate::Gate;
            let argv: Vec<String> = p.argv.iter().map(|a| a.to_string()).collect();
            match decide_session_job(f, sid, &cwd, &argv, norn::matrix::Action::Network).await {
                Gate::Allow => Some(crate::agents::launch::NetCell::ProviderAndPackages),
                Gate::Never(_) => None,
                Gate::Ask(card) => {
                    return Err(error(
                        ErrorCode::NotAllowed,
                        format!("this job's network needs the user's yes (matrix card {card})"),
                    ));
                }
            }
        }
        (None, CheckKind::Container) => {
            (p.network == Some(true)).then_some(crate::agents::launch::NetCell::ProviderAndPackages)
        }
        _ => None,
    };
    let container = match (&p.image, kind) {
        (Some(image), CheckKind::Container) => Some(ContainerJob {
            image: image.to_string(),
            caps: crate::settings::containers::caps(&f.settings.current().loaded.values),
            net,
        }),
        (None, CheckKind::Container) => {
            return Err(error(
                ErrorCode::InvalidParams,
                "image: a container job names an image",
            ));
        }
        _ => None,
    };
    phases.end("network");
    let place = placement(f, c, &ask, machine, runners).await?;
    phases.end("placement");
    // a Mac job runs on a Mac runner as a host job: never in a container, never on this machine
    if place.os == forseti::Os::Macos && (container.is_some() || place.local_only) {
        return Err(error(
            ErrorCode::InvalidParams,
            "os: a macos job runs on a Mac runner, never in a container or on this machine only",
        ));
    }
    let spec = ExecSpec {
        starter: match gate {
            Some(g) => Starter::Sealed(format!("sealed-{}", g.label)),
            None => c.sid.clone().map_or(Starter::User, Starter::Session),
        },
        cwd,
        worktree,
        argv: p.argv.iter().map(|a| a.to_string()).collect(),
        timebox: requested_timebox(&ask),
        kind,
        container,
        user,
        place,
    };
    let id = r
        .start(spec)
        .await
        .map_err(|r| error(ErrorCode::InvalidParams, r.message))?;
    phases.end("start");
    phases.log_if_slow(&id);
    let text = if r.is_queued(&id).await {
        let why = r
            .get(&id)
            .await
            .and_then(|row| {
                row.waiting
                    .or(row.machine.map(|m| format!("it runs on {m}")))
            })
            .unwrap_or_else(|| "it waits for room".into());
        format!(
            "job {id} is queued ({why}); it starts when a machine admits it: end your turn, you will be woken with the result"
        )
    } else {
        format!("job {id} runs: end your turn; you will be woken with the result")
    };
    Ok(Started { text, id })
}

/// An `exec/start`'s phases in real time: each [`Phases::end`] closes one; [`Phases::log_if_slow`] logs them all when
/// the whole start took over a second (a slow start lets a review overtake the run it should see).
struct Phases {
    began: stund::real::Instant,
    last: stund::real::Instant,
    done: Vec<(&'static str, Duration)>,
}

impl Phases {
    fn new() -> Self {
        let now = crate::clock::real_now();
        Phases {
            began: now,
            last: now,
            done: Vec::new(),
        }
    }

    fn end(&mut self, phase: &'static str) {
        let now = crate::clock::real_now();
        self.done.push((phase, now - self.last));
        self.last = now;
    }

    fn log_if_slow(&self, id: &str) {
        let total = self.last - self.began;
        if total > Duration::from_secs(1) {
            let each: Vec<String> = self
                .done
                .iter()
                .map(|(p, d)| format!("{p} {} ms", d.as_millis()))
                .collect();
            tracing::info!(
                job = id,
                "exec/start took {} ms: {}",
                total.as_millis(),
                each.join(", ")
            );
        }
    }
}

pub async fn get(f: &Front, c: &Caller, p: ById) -> Result<ExecRow, Error> {
    let r = runner(f)?;
    // after a restart the queue is put back in the background: a queued job read before that has no `waiting`
    r.restored().await;
    visible(r, c, p.id.as_str()).await
}

pub async fn list(f: &Front, _: &Caller, p: ListParams) -> Result<Jobs, Error> {
    let r = runner(f)?;
    r.restored().await;
    let scope = format!(
        "exec/list|{}|{}",
        p.session.as_ref().map_or("", |s| s.as_str()),
        p.running == Some(true)
    );
    let page = Page::resolve(
        p.limit,
        p.cursor.as_ref(),
        LIST_DEFAULT_LIMIT,
        LIST_MAX_LIMIT,
        &scope,
    )?;
    let all = r
        .list(
            p.session.as_ref().map(|s| s.as_str()),
            p.running == Some(true),
        )
        .await?;
    let (jobs, info) = page_vec(all, &page, &scope, |j| j.id.clone())?;
    Ok(Jobs {
        jobs,
        next: info.next,
        remaining: info.remaining,
    })
}

pub async fn stop(f: &Front, c: &Caller, p: ById) -> Result<ExecRow, Error> {
    let r = runner(f)?;
    visible(r, c, p.id.as_str()).await?;
    r.stop(p.id.as_str()).await
}

/// `exec/bump`: a queued job raised to priority 1 (classes `[User]`: the registry refuses every other connection).
pub async fn bump(f: &Front, _: &Caller, p: ById) -> Result<ExecRow, Error> {
    let id = p.id.as_str();
    runner(f)?.bump(id).await.ok_or_else(|| {
        error(
            ErrorCode::InvalidParams,
            format!("job {id} is not in the queue"),
        )
    })
}

pub async fn log(f: &Front, c: &Caller, p: LogParams) -> Result<LogSlice, Error> {
    let r = runner(f)?;
    let id = p.id.as_str();
    let row = visible(r, c, id).await?;
    let running = matches!(row.status, ExecStatus::Running | ExecStatus::Queued);
    let slice = LogSlice {
        id: row.id,
        from: None,
        lines: vec![],
        next: None,
        running,
        at: None,
        next_at: None,
        first: None,
        text: None,
        times: vec![],
    };
    if let Some(at) = p.at {
        return Ok(within_budget(p.max_bytes.unwrap_or(LOG_BYTES), |max| {
            let slice = slice.clone();
            async move {
                let b = r.log_bytes_async(id, at, max).await;
                LogSlice {
                    lines: b.text.lines().map(str::to_owned).collect(),
                    at: Some(b.at),
                    next_at: Some(b.next_at),
                    first: Some(b.first),
                    text: Some(b.text),
                    times: b.times,
                    ..slice
                }
            }
        })
        .await);
    }
    if let Some(bytes) = p.tail_bytes {
        return Ok(within_budget(bytes, |bytes| {
            let slice = slice.clone();
            async move {
                LogSlice {
                    lines: r.log_tail_async(id, bytes).await,
                    ..slice
                }
            }
        })
        .await);
    }
    let from = p.from.unwrap_or(0);
    let n = p.n.unwrap_or(200);
    Ok(within_budget(n, |n| {
        let slice = slice.clone();
        async move {
            let n = n as usize;
            let mut lines = r.log_slice_async(id, from as usize, n + 1).await;
            let more = lines.len() > n;
            lines.truncate(n);
            LogSlice {
                from: Some(from),
                next: more.then(|| from + n as u64),
                lines,
                ..slice
            }
        }
    })
    .await)
}

/// The slice that READ answers for FIRST (bytes of log, or lines), asked again for half as many until the answer's
/// JSON line (escapes counted: a control byte is six) is inside [`REPLY_BUDGET`]. The answer says where the next read
/// starts, so a cut loses nothing.
async fn within_budget<F, Fut>(first: u64, mut read: F) -> LogSlice
where
    F: FnMut(u64) -> Fut,
    Fut: std::future::Future<Output = LogSlice>,
{
    let mut n = first;
    loop {
        let slice = read(n).await;
        let fits = serde_json::to_string(&slice)
            .map_or(true, |line| line.len() <= runstav::line::REPLY_BUDGET);
        if fits || n <= 1 {
            return slice;
        }
        n /= 2;
    }
}

/// The bytes one `exec/log` read by bytes answers when it names no `max_bytes`.
const LOG_BYTES: u64 = 64 * 1024;

/// `exec/log/subscribe`: the caller's connection hears job ID's log from byte AT on (`exec/log-chunk`, `exec/log-resync`
/// and `exec/log-end` events), docs/develop/hub.md, "The log feed".
pub async fn log_subscribe(
    f: &Front,
    c: &Caller,
    p: runstav::methods::exec::LogSubscribe,
) -> Result<runstav::methods::exec::LogSubscribed, Error> {
    let r = runner(f)?;
    let row = visible(r, c, p.id.as_str()).await?;
    let editors = f.editors.clone();
    let conn = c.conn_id;
    let sink: leidangr::exec::feed::Sink = Box::new(move |e| {
        use leidangr::exec::feed::{Delivery, FeedEvent};
        let (name, data) = match e {
            FeedEvent::Chunk(x) => ("exec/log-chunk", serde_json::to_value(x)),
            FeedEvent::Resync(x) => ("exec/log-resync", serde_json::to_value(x)),
            FeedEvent::End(x) => ("exec/log-end", serde_json::to_value(x)),
        };
        let Ok(data) = data else {
            return Delivery::Sent;
        };
        match editors.send_to_lossy(conn, name, data) {
            kall::Delivery::Sent => Delivery::Sent,
            kall::Delivery::Dropped => Delivery::Backed,
            kall::Delivery::Gone => Delivery::Gone,
        }
    });
    let s = r.follow_log(conn, p.id.as_str(), p.at, sink).await?;
    Ok(runstav::methods::exec::LogSubscribed {
        id: row.id,
        from: s.from,
        pruned: s.pruned,
    })
}

/// `exec/log/unsubscribe`: the caller's connection no longer hears job ID's log. A job the hub does not know is refused;
/// the answer says whether the connection followed it.
pub async fn log_unsubscribe(f: &Front, c: &Caller, p: ById) -> Result<bool, Error> {
    let r = runner(f)?;
    visible(r, c, p.id.as_str()).await?;
    Ok(r.queue()
        .is_some_and(|q| q.feed().unsubscribe(c.conn_id, p.id.as_str())))
}

mod send;

#[cfg(test)]
mod tests;
