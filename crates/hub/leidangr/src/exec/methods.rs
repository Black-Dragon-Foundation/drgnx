//! The `exec/*` method handlers: they reach the hub only through [`crate::host::Host`].

use super::*;
use crate::host::{Facts, HandlerSetting, Host, Verdict, unanswered};
use crate::runners::job::publish::Request;
use crate::runners::projects::Projects;
use crate::runners::queue::{self, Machine, Placement, Queue};
use runstav::methods::exec::{
    ById, ExecKind, ExecRow, ExecStatus, Jobs, LIST_DEFAULT_LIMIT, LIST_MAX_LIMIT, ListParams,
    LogParams, LogSlice, StartParams, Started,
};
use runstav::page::Page;
use runstav::wire::{Error, ErrorCode};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use stofn::caller::Caller;

mod send;

/// The queue of every machine (the runner opened at the hub's start, [`ensure_open`]).
pub fn queue<H: Host>(f: &H) -> Result<Arc<Queue>, Error> {
    runner(f)?
        .queue()
        .ok_or_else(|| error(ErrorCode::Internal, "exec: the queue is not open yet"))
}

/// The project registry (the runner opened at the hub's start, [`ensure_open`]).
pub async fn projects<H: Host>(f: &H) -> Result<&Projects, Error> {
    runner(f)?
        .projects()
        .await
        .ok_or_else(|| error(ErrorCode::Internal, "exec: the jobs are not open yet"))
}

/// The runner, once [`ensure_open`] has opened it; a runner that is down is refused with its reason.
pub(super) fn runner<H: Host>(f: &H) -> Result<&Runner, Error> {
    let r = f.exec();
    if let Some(why) = r.down() {
        return Err(error(
            ErrorCode::Internal,
            format!("exec: the runners are down: {why}"),
        ));
    }
    if !r.is_open() {
        return Err(error(
            ErrorCode::Internal,
            "exec: the jobs are not open yet",
        ));
    }
    Ok(r)
}

/// Where the request asks its job to run, and what its project's settings and the starter's `machines` cell say.
pub async fn placement<H: Host>(
    f: &H,
    call: &H::Call,
    c: &Caller,
    p: &Ask,
    m: Machine,
    runners: bool,
) -> Result<Placement, Error> {
    // the project's own value (the set the editor sent for it, under its id or slug), else the global one
    let projects = match p.cwd.clone() {
        // a git that cannot answer refuses the start: the global settings are never used in its project's place
        Some(at) => f.project_names(&at).await.map_err(unanswered)?,
        None => vec![],
    };
    let mac_tools = setting(f, &projects, HandlerSetting::MacTools).await?;
    let mac_toolchains = setting(f, &projects, HandlerSetting::MacToolchains).await?;
    // a Mac job needs the Command Line Tools, the project's Homebrew packages and its toolchains; it can't run here,
    // so it is heavy
    let os = match p.os {
        Some(runstav::methods::exec::JobOs::Macos) => forseti::Os::Macos,
        _ => forseti::Os::Linux,
    };
    let features: Vec<String> = if os == forseti::Os::Macos {
        crate::runners::check::mac_features(mac_tools, mac_toolchains)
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
        Some(at) => f.local_send_mode(&at).await.map_err(unanswered)?,
        None => None,
    };
    let send = send::send_mode_from(in_file, setting(f, &projects, HandlerSetting::Send).await?);
    let image = setting(f, &projects, HandlerSetting::Image)
        .await?
        .and_then(|v| v.as_str().map(String::from));
    let weight = setting(f, &projects, HandlerSetting::Weight)
        .await?
        .and_then(|v| v.as_f64())
        .unwrap_or(1.0);
    let visibility = setting(f, &projects, HandlerSetting::ProjectVisibility)
        .await?
        .and_then(|v| v.as_str().map(crate::runners::sync::Visibility::parse))
        .unwrap_or_default();
    let shared_overlay = setting(f, &projects, HandlerSetting::SharedOverlay)
        .await?
        .and_then(|v| v.as_bool())
        == Some(true);
    let origin_key = setting(f, &projects, HandlerSetting::OriginKey)
        .await?
        .and_then(|v| v.as_str().map(String::from))
        .filter(|s| !s.is_empty());
    // the project's heavy patterns mark a job whose command line holds one; nothing else marks a job heavy
    let line = p.argv.join(" ");
    let marked = os == forseti::Os::Macos
        || setting(f, &projects, HandlerSetting::Heavy)
            .await?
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
        Some(_) => {
            let cwd = p.cwd.clone().unwrap_or_default();
            matches!(
                decide_session_job(f, call, &cwd, &p.argv, norn::matrix::Action::Machines).await?,
                Verdict::Allow { .. }
            )
        }
    };
    // the project's own `jobs.sizing` table, when its settings set one that differs from the global one: the queue lets it
    // make the rules safer and never looser
    let global_sizing = setting(f, &[], HandlerSetting::Sizing).await?;
    let sizing = setting(f, &projects, HandlerSetting::Sizing)
        .await?
        .filter(|v| Some(v) != global_sizing.as_ref())
        .filter(|v| v.as_object().is_some_and(|o| !o.is_empty()))
        .map(|v| crate::runners::sizing_table::ProjectSizing::of(&v));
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
        cell_unasked: c.sid.is_some() && !could_leave,
        image,
        images: Default::default(),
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
        start_on: None,
    })
}

/// KEY for the project of PROJECTS, asked of the hub.
pub(super) async fn setting<H: Host>(
    f: &H,
    projects: &[String],
    key: HandlerSetting,
) -> Result<Option<serde_json::Value>, Error> {
    f.setting(projects, key).await.map_err(unanswered)
}

/// The keys REQUESTED by name, when each is on the project's `runners.job-keys` list and, for a session's job,
/// the matrix's `job.keys` allows it (an Ask refuses the start with its card, as `code.edit`'s does).
pub(super) async fn job_keys<H: Host>(
    f: &H,
    call: &H::Call,
    c: &Caller,
    p: &Ask,
    cwd: &std::path::Path,
) -> Result<(), Error> {
    let names = &p.keys;
    if names.is_empty() {
        return Ok(());
    }
    let list = setting(f, &[], HandlerSetting::JobKeys)
        .await?
        .and_then(|v| serde_json::from_value::<Vec<String>>(v).ok())
        .unwrap_or_default();
    crate::runners::keys::on_the_project_list(names, &list)
        .map_err(|why| error(ErrorCode::InvalidParams, format!("keys: {why}")))?;
    if c.sid.is_some() {
        gate_session_job(f, call, cwd, &p.argv, norn::matrix::Action::JobKeys).await?;
    }
    Ok(())
}

/// A session's job runs commands in its worktree: the matrix's `code.edit` decides, as for the session's own tool
/// calls.  An ask is refused here with its card, so the agent tries again once the user said yes.
pub(super) async fn gate_session_job<H: Host>(
    f: &H,
    call: &H::Call,
    cwd: &std::path::Path,
    argv: &[String],
    action: norn::matrix::Action,
) -> Result<(), Error> {
    match decide_session_job(f, call, cwd, argv, action).await? {
        Verdict::Allow { .. } => Ok(()),
        Verdict::Never { why } => Err(error(ErrorCode::NotAllowed, why)),
        Verdict::Ask { card } => Err(error(
            ErrorCode::NotAllowed,
            format!("running this job needs the user's yes (matrix card {card})"),
        )),
    }
}

/// The hub's verdict on ACTION for the job the call's session starts.
pub(super) async fn decide_session_job<H: Host>(
    f: &H,
    call: &H::Call,
    cwd: &std::path::Path,
    argv: &[String],
    action: norn::matrix::Action,
) -> Result<Verdict, Error> {
    let facts = Facts {
        command: Some(argv.join(" ")),
        paths: vec![cwd.to_path_buf()],
    };
    f.judge(call, action, facts).await.map_err(unanswered)
}

pub async fn start<H: Host>(
    f: &H,
    call: &H::Call,
    c: &Caller,
    p: StartParams,
) -> Result<Started, Error> {
    // boxed: the start holds a whole job spec across its awaits, over the dispatch arm's bound (`stofn::arm::ARM_MAX`)
    Box::pin(start_as(f, call, c, p, None)).await
}

// a job the hub starts for a command it doesn't trust: in `stjorn::host` (the orchestration gates make it)
/// A sealed job of the hub's own: the detached tree it works in and its label.
pub struct SealedRun {
    pub tree: PathBuf,
    pub label: String,
    /// The name of this start, when its asker may send it again (its answer was lost): one job for one name.
    pub request: Option<String>,
}

/// The request of a sealed start that has a name: what it asks is its tree, its label and its params.
fn request_of(gate: Option<&SealedRun>, p: &StartParams) -> Result<Option<Request>, Error> {
    use sha2::Digest as _;
    let Some((g, req)) = gate.and_then(|g| Some((g, g.request.as_ref()?))) else {
        return Ok(None);
    };
    let asked = serde_json::to_vec(&(&g.tree, &g.label, p))
        .map_err(|e| error(ErrorCode::Internal, format!("the start's params: {e}")))?;
    let what = sha2::Sha256::digest(asked);
    Ok(Some(Request {
        req: req.clone(),
        what: what.iter().map(|b| format!("{b:02x}")).collect(),
    }))
}

/// What a start says of job ID.
async fn started(r: &Runner, id: String) -> Started {
    let text = if r.is_queued(&id).await {
        let why = r
            .get(&id)
            .await
            .unwrap_or_else(|e| {
                tracing::warn!("job {id}: why it waits is not read: {e}");
                None
            })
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
    Started { text, id }
}

pub async fn start_as<H: Host>(
    f: &H,
    call: &H::Call,
    c: &Caller,
    p: StartParams,
    gate: Option<&SealedRun>,
) -> Result<Started, Error> {
    // the label names the job in its starter
    if let Some(g) = gate
        && (g.label.is_empty()
            || !g
                .label
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
    {
        return Err(crate::agents::session::invalid(
            "label",
            "a sealed job's label: letters, digits, - and _",
        ));
    }
    let request = request_of(gate, &p)?;
    // asked again after the job was made: its gates judged it then
    if let Some(request) = &request
        && let Some(id) = runner(f)?
            .made(request)
            .await
            .map_err(|r| error(ErrorCode::InvalidParams, r.message))?
    {
        return Ok(started(runner(f)?, id).await);
    }
    // a session's start is on its way until it answers: the merge gates wait for the run it brings (`orch::gates`)
    let session_tree = match (gate, &c.sid) {
        (None, Some(_)) => f.worktree(call).await.map_err(unanswered)?,
        _ => None,
    };
    let _starting = session_tree.clone().map(|wt| f.exec().starting(wt));
    // `RATATOSKR_TEST_EXEC_START_HELD` (test-hooks): a session's start answers only after a merge gate has found it on
    // its way and waits for it, as a slow machine's does; held on that event, not on a clock, so load changes nothing
    #[cfg(feature = "test-hooks")]
    if c.sid.is_some() && gate.is_none() {
        static HELD: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *HELD.get_or_init(|| stig::var_os("RATATOSKR_TEST_EXEC_START_HELD").is_some()) {
            f.exec().held_start().await;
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
        if let Some(why) = f.push_refusal(&argv).await.map_err(unanswered)? {
            return Err(error(ErrorCode::NotAllowed, why));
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
    let key_envs = f.key_env_names().await.map_err(unanswered)?;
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
        (None, Some(sid)) => Some(session_tree.ok_or_else(|| {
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
    if c.sid.is_some() {
        let argv: Vec<String> = p.argv.iter().map(|a| a.to_string()).collect();
        gate_session_job(f, call, &cwd, &argv, action).await?;
        phases.end("matrix");
    }
    job_keys(f, call, c, &ask, &cwd).await?;
    phases.end("keys");
    // a confined user_u login can't run rootless podman: refused here, with the cause and an admin's fix
    let confined = if kind == CheckKind::Container {
        crate::clock::blocking(jord::linux::confined::refusal)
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
        (Some(_), CheckKind::Container) => {
            let argv: Vec<String> = p.argv.iter().map(|a| a.to_string()).collect();
            match decide_session_job(f, call, &cwd, &argv, norn::matrix::Action::Network).await? {
                Verdict::Allow { .. } => Some(crate::agents::launch::NetCell::ProviderAndPackages),
                Verdict::Never { .. } => None,
                Verdict::Ask { card } => {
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
            caps: f.container_caps().await.map_err(unanswered)?,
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
    let place = placement(f, call, c, &ask, machine, runners).await?;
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
    let id = match request {
        Some(request) => r.start_once(spec, request).await,
        None => r.start(spec).await,
    }
    .map_err(|r| error(ErrorCode::InvalidParams, r.message))?;
    phases.end("start");
    phases.log_if_slow(&id);
    Ok(started(r, id).await)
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

pub async fn get<H: Host>(f: &H, c: &Caller, p: ById) -> Result<ExecRow, Error> {
    let r = runner(f)?;
    // after a restart the queue is put back in the background: a queued job read before that has no `waiting`
    r.restored().await;
    visible(r, c, p.id.as_str()).await
}

pub async fn list<H: Host>(f: &H, _: &Caller, p: ListParams) -> Result<Jobs, Error> {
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
    let (jobs, info) = r
        .list_page(
            p.session.as_ref().map(|s| s.as_str()),
            p.running == Some(true),
            &page,
            &scope,
        )
        .await?;
    Ok(Jobs {
        jobs,
        next: info.next,
        remaining: info.remaining,
    })
}

pub async fn stop<H: Host>(f: &H, c: &Caller, p: ById) -> Result<ExecRow, Error> {
    let r = runner(f)?;
    visible(r, c, p.id.as_str()).await?;
    r.stop(p.id.as_str()).await
}

/// `exec/bump`: a queued job raised to priority 1 (classes `[User]`: the registry refuses every other connection).
pub async fn bump<H: Host>(f: &H, _: &Caller, p: ById) -> Result<ExecRow, Error> {
    let id = p.id.as_str();
    let row = runner(f)?.bump(id).await.map_err(wire_of)?;
    row.ok_or_else(|| {
        error(
            ErrorCode::InvalidParams,
            format!("job {id} is not in the queue"),
        )
    })
}

pub async fn log<H: Host>(f: &H, c: &Caller, p: LogParams) -> Result<LogSlice, Error> {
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
pub async fn log_subscribe<H: Host>(
    f: &H,
    c: &Caller,
    p: runstav::methods::exec::LogSubscribe,
) -> Result<runstav::methods::exec::LogSubscribed, Error> {
    let r = runner(f)?;
    let row = visible(r, c, p.id.as_str()).await?;
    let teller = f.teller();
    let conn = c.conn_id;
    let sink: crate::exec::feed::Sink = Box::new(move |e| {
        use crate::exec::feed::{Delivery, FeedEvent};
        let (name, data) = match e {
            FeedEvent::Chunk(x) => ("exec/log-chunk", serde_json::to_value(x)),
            FeedEvent::Resync(x) => ("exec/log-resync", serde_json::to_value(x)),
            FeedEvent::End(x) => ("exec/log-end", serde_json::to_value(x)),
        };
        let Ok(data) = data else {
            return Delivery::Sent;
        };
        teller.tell(conn, name, data, true)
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
pub async fn log_unsubscribe<H: Host>(f: &H, c: &Caller, p: ById) -> Result<bool, Error> {
    let r = runner(f)?;
    visible(r, c, p.id.as_str()).await?;
    Ok(r.queue()
        .is_some_and(|q| q.feed().unsubscribe(c.conn_id, p.id.as_str())))
}

#[cfg(test)]
mod budget_tests {
    use super::*;

    /// [14a] an `exec/log` answer stays inside the reply budget after JSON escaping: bytes of log that escape to six bytes
    /// each (a control byte) are read again for half as many until the line fits, and the answer's `next_at` is where the
    /// next read starts (a cut loses nothing)
    #[test]
    fn an_exec_log_answer_stays_inside_the_budget_after_escaping() {
        saman::block_on_current(async move {
            let asked = std::cell::RefCell::new(Vec::new());
            let slice = within_budget(runstav::methods::exec::LOG_TAIL_MAX, |max| {
                asked.borrow_mut().push(max);
                async move {
                    LogSlice {
                        id: "j".into(),
                        from: None,
                        lines: vec![],
                        next: None,
                        running: false,
                        at: Some(0),
                        next_at: Some(max),
                        first: Some(0),
                        text: Some("\u{1}".repeat(max as usize)),
                        times: vec![],
                    }
                }
            })
            .await;
            let line = serde_json::to_string(&slice).unwrap();
            assert!(
                line.len() <= runstav::line::REPLY_BUDGET,
                "{} bytes of line",
                line.len()
            );
            let text = slice.text.as_deref().unwrap();
            assert!(
                text.len() * 6 > runstav::line::REPLY_BUDGET / 4,
                "cut once too far: {} bytes",
                text.len()
            );
            assert_eq!(
                slice.next_at,
                Some(text.len() as u64),
                "the next read starts after what was read"
            );
            // a read that fits at once is asked once
            let asked_small = std::cell::Cell::new(0);
            let small = within_budget(1000, |max| {
                asked_small.set(asked_small.get() + 1);
                async move {
                    LogSlice {
                        id: "j".into(),
                        from: None,
                        lines: vec![],
                        next: None,
                        running: false,
                        at: Some(0),
                        next_at: Some(max),
                        first: Some(0),
                        text: Some("a".repeat(max as usize)),
                        times: vec![],
                    }
                }
            })
            .await;
            assert_eq!(asked_small.get(), 1);
            assert_eq!(small.text.as_deref().map(str::len), Some(1000));
        })
    }
}
