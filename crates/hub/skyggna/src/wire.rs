//! The `debug/*` methods (runstav `methods::debug`): the picker's configurations, starting one (inputs and trust first),
//! the controls and frame selection; the adapters started over stdio or TCP, or reached at `debugServer`; and
//! `runInTerminal`'s terminals through the hub's ([`Host::terminals`]).

use super::adapters::{self, Adapter, Table, Transport};
use super::breakpoints::{Col, InstrOp, Op as BpOp, chars_of, col_of};
use super::launch::{self, LaunchFile, Need, Os, Vars};
use super::session::{Op, Request, Start};
use super::{Debug, Launcher};
use crate::host::Host;
use runstav::methods::Params;
use runstav::methods::debug::{
    BreakpointLocation, CompletionTarget, DebugBreakpointLocations, DebugBreakpointLocationsList,
    DebugBreakpointOp, DebugBreakpoints, DebugBreakpointsView, DebugCompletionList,
    DebugCompletions, DebugConfig, DebugConfigList, DebugConfigs, DebugControl,
    DebugDataBreakpoint, DebugDataBreakpoints, DebugDisassemble, DebugDisassembly, DebugFileError,
    DebugHotReload, DebugHotReloaded, DebugInstall, DebugMemory, DebugMemoryWritten, DebugMissing,
    DebugReadMemory, DebugRunToCursor, DebugSelect, DebugSource, DebugSourceText, DebugStart,
    DebugStarted, DebugWriteMemory, DisassembledInstruction,
};
use runstav::types::JsonObject;
use runstav::wire::{Error, ErrorCode};
use serde_json::{Value, json};
use skald::builtin::Languages;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use stofn::caller::Caller;

/// The largest launch.json read, in bytes.
pub const LAUNCH_MAX: u64 = 1 << 20;
// how an adapter is reached lives in `skyggna::launchers`; the old paths (`wire::Spawned`, `wire::connect_tcp`) hold
pub use super::launchers::{LISTEN_WITHIN, Server, Spawned, connect_tcp, over_tcp};

/// The debug state the front keeps: the sessions (made on first use) and each root's last start. Which roots are
/// trusted is not kept here: the list of `drgnx trust` is its one place ([`Host::trusted`]).
#[derive(Default)]
pub struct Hub {
    debug: OnceLock<Debug>,
    last: Mutex<HashMap<String, String>>,
    /// The what-if forks (`fork_wire`), made on first use.
    pub(super) forks: OnceLock<super::fork_hub::Forks>,
    /// The bisects over the edit history (`debug/bisect*`).
    pub(super) bisects: super::bisect_wire::Bisects,
    /// The origin trails (`debug/origin`).
    pub(super) origins: super::origin_wire::Origins,
}

impl Hub {
    /// The hub's debugger: made once, by [`Hub::bind`] at the server's start. A call before the bind is refused
    /// ([`not_bound`]), never a panic.
    pub fn debug(&self) -> villa::Result<&Debug> {
        self.debug.get().ok_or_else(not_bound)
    }

    /// The debugger, made from the bound FRONT (its shell env is the hub's by then): the breakpoint stores' load starts
    /// as an owner of the front's stop tree.
    fn make(front: &dyn Host) -> Debug {
        let d = Debug::with_store(
            front.sink(),
            front.terminals(),
            runstav::paths::state_dir(&front.shell_env().paths_env()).join("debug-breakpoints"),
            front.tree(),
        );
        d.on_parsers(front.parsers());
        // every session is recorded (spec §19.2), sealed under the keyring's key: read now, never asked for
        let rec = d.record_into(super::runs_wire::opts(front));
        crate::clock::spawn("debug:runs-key", async move {
            if let Err(u) = rec.unlock().await {
                tracing::info!(target: "drgnx::debug", "recorded runs: {}", u.why());
            }
        });
        d
    }

    /// The front, once it is in its `Arc`: a bisect's jobs outlive the call that started it. The one place the debugger
    /// is made (a second bind keeps the first one's).
    pub fn bind(&self, front: Arc<dyn Host>) {
        let front = &front;
        self.bisects.bind(front);
        let debug = self.debug.get_or_init(|| Hub::make(&**front));
        // a project that starts debugging: its agents get the debugger's tools in their running sessions
        let weak = Arc::downgrade(front);
        debug.on_state(Arc::new(move |roots| {
            if let Some(f) = weak.upgrade() {
                crate::clock::spawn("sessions:debug-tools", async move {
                    f.debug_seen(roots).await;
                });
            }
        }));
        // the breakpoints sent to an editor carry the buffer positions of their lines (the edit history's mirror)
        let weak = Arc::downgrade(front);
        debug.on_lines(Arc::new(move |path: String| {
            let weak = weak.clone();
            Box::pin(async move {
                let f = weak.upgrade()?;
                f.mirror_lines(&path).await
            })
        }));
        self.origins
            .set_replay(Arc::new(super::origin_wire::ForkReplay {
                front: Arc::downgrade(front),
            }));
    }

    /// The roots that debug (a live session's or a recorded run's), for the agents' tool lists.
    pub fn debugged_roots(&self, b: &saman::Blocking) -> Vec<String> {
        self.debug()
            .map(|d| d.debugged_roots(b))
            .unwrap_or_default()
    }

    /// The hub is stopping: every session stops (children first).
    pub async fn shutdown(&self) {
        if let Some(d) = self.debug.get() {
            d.shutdown().await;
        }
    }
}

/// A debug call before [`Hub::bind`] made the debugger.
fn not_bound() -> villa::Error {
    villa::Error::unavailable("the debug hub is not bound")
}

fn err(message: impl ToString) -> Error {
    Error::new(ErrorCode::Internal, message.to_string())
}

fn bad(path: &str, message: impl ToString) -> Error {
    Error::new(ErrorCode::InvalidParams, message.to_string()).with_path(path)
}

/// ROOT's `.vscode/launch.json`: none when there is none; a syntax error with its place.
fn read_launch(b: &saman::Blocking, root: &str) -> (Option<LaunchFile>, Option<DebugFileError>) {
    let path = Path::new(root).join(".vscode/launch.json");
    let shown = path.display().to_string();
    let text = match eitri::fs::metadata(b, &path) {
        Err(_) => return (None, None),
        Ok(m) if m.len() > LAUNCH_MAX => {
            return (
                None,
                Some(DebugFileError {
                    path: shown,
                    line: 1,
                    col: 1,
                    message: format!("launch.json is larger than {LAUNCH_MAX} bytes"),
                }),
            );
        }
        Ok(_) => match eitri::fs::read_to_string(b, &path) {
            Ok(t) => t,
            Err(e) => {
                return (
                    None,
                    Some(DebugFileError {
                        path: shown,
                        line: 1,
                        col: 1,
                        message: e.to_string(),
                    }),
                );
            }
        },
    };
    match launch::parse(&text) {
        Ok(f) => (Some(f), None),
        Err(e) => (
            None,
            Some(DebugFileError {
                path: shown,
                line: e.line as u32,
                col: e.col as u32,
                message: e.message,
            }),
        ),
    }
}

/// ROOT's `.vscode/launch.json` ([`read_launch`]) and the text of its `.vscode/tasks.json` (none when it does not read),
/// read on one blocking thread.
pub(super) struct Disk {
    pub launch: (Option<LaunchFile>, Option<DebugFileError>),
    pub tasks: Option<String>,
}

pub(super) async fn read_disk(root: &str) -> Result<Disk, Error> {
    let root = root.to_owned();
    crate::clock::blocking(move |b| Disk {
        launch: read_launch(b, &root),
        tasks: eitri::fs::read_to_string(b, Path::new(&root).join(".vscode/tasks.json")).ok(),
    })
    .await
    .map_err(err)
}

/// The steps CONFIG's `preLaunchTask` and `postDebugTask` run ([`super::tasks::before_launch`], `after_debug`), the
/// strings through VARS and ANSWERS: tasks.json is read on a blocking thread. AFTER false: no `postDebugTask` steps.
pub(super) async fn task_steps(
    root: &str,
    config: &Value,
    vars: &launch::Vars,
    answers: &HashMap<String, String>,
    after: bool,
) -> Result<(Vec<super::tasks::Step>, Vec<super::tasks::Step>), Error> {
    let (root, config, vars, answers) = (
        PathBuf::from(root),
        config.clone(),
        vars.clone(),
        answers.clone(),
    );
    crate::clock::blocking(move |b| {
        let subst =
            |s: &str| match launch::substitute(b, &Value::String(s.to_owned()), &vars, &answers)? {
                Value::String(s) => Ok(s),
                _ => Ok(s.to_owned()),
            };
        let steps = super::tasks::before_launch(b, &root, &config, Os::this(), &subst)?;
        let after = if after {
            super::tasks::after_debug(b, &root, &config, Os::this(), &subst)?
        } else {
            Vec::new()
        };
        Ok::<_, villa::Error>((steps, after))
    })
    .await
    .map_err(err)?
    .map_err(err)
}

/// The user's adapters (ADAPTERS, in the table's fields), then drgnx's.
pub(super) fn table(languages: &Languages, user: &[JsonObject]) -> Result<Table, Error> {
    let mut all = Vec::with_capacity(user.len());
    for (i, a) in user.iter().enumerate() {
        let a: Adapter = serde_json::from_value(Value::Object(a.clone().into_inner()))
            .map_err(|e| bad(&format!("adapters/{i}"), e.to_string()))?;
        all.push(a);
    }
    all.extend(Table::of(languages).0);
    Ok(Table(all))
}

/// The languages that the hub's parser set has now.
pub(super) fn languages(front: &dyn Host) -> Arc<Languages> {
    front.parsers().current().kinds().languages().clone()
}

fn text(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_owned()
}

fn entry(id: String, source: &str, c: &Value, needs_trust: bool) -> DebugConfig {
    DebugConfig {
        id,
        name: text(c, "name"),
        source: source.into(),
        ty: text(c, "type"),
        request: text(c, "request"),
        needs_trust,
        missing: None,
    }
}

/// Where adapters are looked for: the shell's `PATH` and drgnx's tools folder.
fn adapter_env(front: &dyn Host) -> adapters::Env {
    let path = front
        .shell_env()
        .vars_os()
        .iter()
        .find(|(k, _)| k == "PATH")
        .map(|(_, v)| std::env::split_paths(v).collect())
        .unwrap_or_default();
    adapters::Env {
        path,
        tools: tools_dir(front),
    }
}

/// CONFIG's adapter when TABLE has it and it is not found in ENV (a `debugServer` configuration needs none here), with
/// how drgnx installs it.
fn missing_of(
    b: &saman::Blocking,
    table: &Table,
    env: &adapters::Env,
    config: &Value,
) -> Option<DebugMissing> {
    if matches!(launch::debug_server(config), Ok(Some(_))) {
        return None;
    }
    let a = table.for_type(&text(config, "type")).ok()?;
    if adapters::find(b, a, env).is_some() {
        return None;
    }
    let plan = a
        .install
        .as_ref()
        .filter(|_| !a.not_built_in)
        .and_then(|i| super::install::plan(i, &super::install::platform_key()).ok());
    let (install, command) = match plan {
        Some(super::install::Plan::System(c)) => ("system", Some(c)),
        Some(super::install::Plan::Pip { .. }) => ("pip", None),
        Some(
            super::install::Plan::Archive { .. }
            | super::install::Plan::File { .. }
            | super::install::Plan::Parts(_),
        ) => ("download", None),
        None => ("none", None),
    };
    Some(DebugMissing {
        adapter: a.id.clone(),
        name: a.name.clone(),
        install: install.into(),
        command,
    })
}

async fn configs(front: &dyn Host, p: DebugConfigs) -> Result<DebugConfigList, Error> {
    let needs_trust = !front.trusted(Path::new(&p.root)).await;
    let (file, error) = read_disk(&p.root).await?.launch;
    let mut out = vec![];
    // an adapter not found marks its rows (the picker offers its install); a table that does not read marks none
    let languages = languages(front);
    let env = table(&languages, &p.adapters)
        .is_ok()
        .then(|| adapter_env(front));
    // the rows whose adapter is looked for, with their configuration: one blocking pass sets `missing` after
    let mut marks: Vec<(usize, Value)> = vec![];
    if let Some(f) = &file {
        for i in launch::listed(&f.configs) {
            marks.push((out.len(), f.configs[i].clone()));
            out.push(entry(
                format!("launch:{i}"),
                "launch",
                &f.configs[i],
                needs_trust,
            ));
        }
        for i in launch::listed(&f.compounds) {
            out.push(entry(
                format!("compound:{i}"),
                "compound",
                &f.compounds[i],
                needs_trust,
            ));
        }
    }
    for (i, c) in p.user.iter().enumerate() {
        let c = Value::Object(c.clone().into_inner());
        marks.push((out.len(), c.clone()));
        out.push(entry(format!("user:{i}"), "user", &c, needs_trust));
    }
    if let Some(lang) = &p.language {
        for (i, c) in table(&languages, &p.adapters)?
            .defaults_for(lang)
            .iter()
            .enumerate()
        {
            marks.push((out.len(), c.clone()));
            out.push(entry(format!("default:{i}"), "default", c, needs_trust));
        }
    }
    if let Some(env) = env {
        let user = p.adapters.clone();
        let missing = crate::clock::blocking(move |b| {
            let t = table(&languages, &user).ok()?;
            Some(
                marks
                    .into_iter()
                    .map(|(i, c)| (i, missing_of(b, &t, &env, &c)))
                    .collect::<Vec<_>>(),
            )
        })
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
        for (i, m) in missing {
            out[i].missing = m;
        }
    }
    let last = saman::lock(&front.debug().last).get(&p.root).cloned();
    Ok(DebugConfigList {
        configs: out,
        last,
        error,
    })
}

/// The configuration ID names, and the inputs it may use; LAUNCH is ROOT's launch.json as [`read_disk`] read it.
pub(super) fn config_of(
    p: &DebugStart,
    table: &Table,
    launch: (Option<LaunchFile>, Option<DebugFileError>),
) -> Result<(Value, Vec<Value>), Error> {
    let (kind, n) = p
        .config
        .split_once(':')
        .ok_or_else(|| bad("config", "launch:N, user:N, default:N or compound:N"))?;
    let n: usize = n
        .parse()
        .map_err(|_| bad("config", "launch:N, user:N, default:N or compound:N"))?;
    let gone = || bad("config", format!("no configuration {}", p.config));
    match kind {
        "launch" => {
            let (file, error) = launch;
            if let Some(e) = error {
                return Err(err(format!(
                    "{}:{}:{}: {}",
                    e.path, e.line, e.col, e.message
                )));
            }
            let f = file.ok_or_else(gone)?;
            let c = f.configs.get(n).cloned().ok_or_else(gone)?;
            Ok((c, f.inputs))
        }
        "user" => p
            .user
            .get(n)
            .map(|c| (Value::Object(c.clone().into_inner()), vec![]))
            .ok_or_else(gone),
        "default" => {
            let lang = p.language.as_deref().ok_or_else(gone)?;
            table
                .defaults_for(lang)
                .get(n)
                .cloned()
                .map(|c| (c, vec![]))
                .ok_or_else(gone)
        }
        _ => Err(gone()),
    }
}

pub(super) fn need_json(n: &Need) -> Value {
    match n {
        Need::Input {
            id,
            kind,
            description,
            default,
            options,
            password,
        } => json!({"input": {
            "id": id, "kind": kind, "description": description, "default": default,
            "options": options, "password": password,
        }}),
        Need::PickProcess => json!("pickProcess"),
    }
}

/// The variables of P's start; TASKS is the text of ROOT's `.vscode/tasks.json` ([`read_disk`]).
pub(super) fn vars(front: &dyn Host, p: &DebugStart, tasks: Option<&str>) -> Vars {
    let root = PathBuf::from(&p.root);
    let name = root
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let env: HashMap<String, String> = front
        .shell_env()
        .vars_os()
        .into_iter()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect();
    let home = env
        .get(stig::HOME_VAR)
        .map(PathBuf::from)
        .unwrap_or_default();
    let config = launch::CONFIG_NAMES
        .iter()
        .filter_map(|(_, d)| {
            front
                .settings()
                .effective(d, Some(&p.root))
                .map(|(v, _)| ((*d).to_owned(), v))
        })
        .collect();
    Vars {
        roots: vec![(name, root)],
        file: p.file.as_ref().map(PathBuf::from),
        line: p.line,
        col: p.col,
        selection: p.selection.clone(),
        home,
        exec_path: std::env::current_exe().unwrap_or_default(),
        default_build_task: tasks
            .and_then(|t| super::tasks::parse(t).ok())
            .and_then(|t| super::tasks::default_build_task(&t)),
        env,
        config,
    }
}

/// [`launch::substitute`] on a blocking thread (a variable may read the disk).
pub(super) async fn substituted(
    config: &Value,
    vars: &Vars,
    answers: &HashMap<String, String>,
) -> villa::Result<Value> {
    let (config, vars, answers) = (config.clone(), vars.clone(), answers.clone());
    crate::clock::blocking(move |b| launch::substitute(b, &config, &vars, &answers))
        .await
        .and_then(|r| r)
}

/// Where the adapters drgnx installs live: `<data>/debug-adapters` (its Python venv is `venv/`).
pub(super) fn tools_dir(front: &dyn Host) -> PathBuf {
    runstav::paths::data_dir(&front.shell_env().paths_env()).join("debug-adapters")
}

async fn launcher(
    front: &dyn Host,
    root: &str,
    file: Option<&str>,
    config: &Value,
    adapter: &Adapter,
) -> villa::Result<Arc<dyn Launcher>> {
    if let Some(addr) = launch::debug_server(config)? {
        return Ok(Arc::new(Server { addr }));
    }
    let env_os = front.shell_env().vars_os();
    let (a, searched) = (adapter.clone(), adapter_env(front));
    let (found, env) =
        crate::clock::blocking(move |b| (adapters::find(b, &a, &searched), searched)).await?;
    let found = found
        .ok_or_else(|| {
            format!(
                "{} is not installed: install it with Debug: Install Adapter, or put it on PATH",
                adapter.name
            )
        })
        .map_err(|e| villa::Error::invalid(e.to_string()))?;
    if let Some(lsp) = adapter.start.as_ref().and_then(|s| s.lsp_command.clone()) {
        let base = runstav::paths::data_dir(&front.shell_env().paths_env()).join("debug-lsp");
        return Ok(Arc::new(super::lsp_command::LspLauncher::new(
            lsp,
            tools_dir(front),
            PathBuf::from(root),
            file.map(PathBuf::from),
            base,
            env_os,
        )));
    }
    let tcp = adapter.start.as_ref().is_some_and(|s| s.stdio.is_none());
    let port = if tcp {
        Some(
            adapters::free_port()
                .map_err(|e| villa::Error::invalid(format!("no free port: {e}")))?,
        )
    } else {
        None
    };
    let (how, argv) = adapters::command(adapter, &found, &env, port)?;
    Ok(Arc::new(Spawned {
        argv,
        env: env_os,
        cwd: PathBuf::from(root),
        port: (how == Transport::Tcp).then_some(port).flatten(),
    }))
}

fn needs_trust() -> DebugStarted {
    DebugStarted {
        needs: Some(json!("trust")),
        ..DebugStarted::default()
    }
}

async fn start(front: &dyn Host, caller: &Caller, p: DebugStart) -> Result<DebugStarted, Error> {
    if !front.trusted(Path::new(&p.root)).await {
        return Ok(needs_trust());
    }
    if let Some(n) = p.config.strip_prefix("compound:") {
        if p.on_runner.is_some() {
            return Err(bad(
                "onRunner",
                "a compound does not run on a runner: start one configuration",
            ));
        }
        let n = n.to_owned();
        return Box::pin(start_compound(front, caller, p, &n)).await;
    }
    let table = table(&languages(front), &p.adapters)?;
    let disk = read_disk(&p.root).await?;
    let (config, inputs) = config_of(&p, &table, disk.launch)?;
    let config = launch::for_platform(&config, Os::this());
    let answers: HashMap<String, String> = p
        .inputs
        .iter()
        .map(|a| (a.id.clone(), a.value.clone()))
        .collect();
    let needs = launch::needs(&config, &inputs, &answers).map_err(err)?;
    if !needs.is_empty() {
        return Ok(DebugStarted {
            needs: Some(Value::Array(needs.iter().map(need_json).collect())),
            ..DebugStarted::default()
        });
    }
    launch::check_answers(&config, &inputs, &answers).map_err(|e| bad("inputs", e))?;
    let vars = vars(front, &p, disk.tasks.as_deref());
    let mut config = substituted(&config, &vars, &answers).await.map_err(err)?;
    if p.no_debug {
        config["noDebug"] = Value::Bool(true);
    }
    let config_hash = super::record::config_hash(&config);
    let ty = text(&config, "type");
    let adapter = table.for_type(&ty).map_err(err)?;
    // preLaunchTask: its steps run to the end (a background one to its end pattern) first; a failure is the start's
    // error. postDebugTask's are checked now, so a wrong name stops the start too
    let (steps, after) = task_steps(&p.root, &config, &vars, &answers, true).await?;
    // a session on a runner is built by its stage: the tasks of this machine do not run
    let (steps, after) = match &p.on_runner {
        Some(_) if text(&config, "request") == "attach" => {
            return Err(bad(
                "onRunner",
                "an attach configuration has no program to run on a runner",
            ));
        }
        Some(_) => (Default::default(), Default::default()),
        None => (steps, after),
    };
    let watches = run_tasks(front, caller.conn_id, p.terminal, &steps)
        .await
        .map_err(err)?;
    // after the tasks: a TCP adapter's free port is picked just before it starts
    let launcher = match &p.on_runner {
        Some(on) => super::onrunner::launcher(front, caller, &p.root, &on.stage, adapter).await,
        None => launcher(front, &p.root, p.file.as_deref(), &config, adapter).await,
    }
    .map_err(err)?;
    let start = Start {
        name: text(&config, "name"),
        adapter_id: ty,
        request: if text(&config, "request") == "attach" {
            Request::Attach
        } else {
            Request::Launch
        },
        arguments: launch::adapter_arguments(&config),
        breakpoints: vec![],
        functions: vec![],
        exception_filters: None,
        exception_conditions: Default::default(),
    };
    // the run keeps the start as sent, without the answers to its inputs
    let mut sent = json!(p);
    if let Some(o) = sent.as_object_mut() {
        o.remove("inputs");
    }
    let rec = super::record::Launch {
        config_hash: Some(config_hash),
        start: sent,
        unsaved: p.unsaved.clone(),
        task: front.task_of(&p.root),
        ..super::record::Launch::default()
    };
    let debug = front.debug().debug().map_err(err)?;
    // the tasks can run for minutes, and the user can take the trust back in that time
    if !front.trusted(Path::new(&p.root)).await {
        return Ok(needs_trust());
    }
    let id = debug
        .start_with(caller.conn_id, &p.root, start, launcher, rec)
        .await
        .map_err(err)?;
    keep_watches(debug, vec![id.clone()], watches);
    // taken back while the start ran: `stop_untrusted` did not see the session then, and it is in the list now
    if !front.trusted(Path::new(&p.root)).await {
        let stop = Op::Stop {
            kill_debuggee: None,
        };
        annall::done(debug.control(&id, stop).await, "wire");
        return Ok(needs_trust());
    }
    if !after.is_empty() {
        let d = debug.clone();
        let env = front.shell_env().vars_os();
        let id = id.clone();
        crate::clock::spawn("debug:post-debug-task", async move {
            d.wait_end(&id).await;
            if let Err(e) = super::tasks::run(&after, &env).await {
                tracing::warn!(target: "drgnx::debug", "postDebugTask of {id}: {e}");
                d.console_say(&id, &format!("postDebugTask failed: {e}"), "important");
            }
        });
    }
    saman::lock(&front.debug().last).insert(p.root, p.config);
    Ok(DebugStarted {
        session: Some(id),
        ..DebugStarted::default()
    })
}

/// Start launch.json's compound N: the inputs of all its members are asked first, its own `preLaunchTask` runs once,
/// then each member starts as `launch:I` (with its own tasks), in the compound's order. A member that fails stops the
/// ones started. With `stopAll`, the end of one stops the others.
async fn start_compound(
    front: &dyn Host,
    caller: &Caller,
    p: DebugStart,
    n: &str,
) -> Result<DebugStarted, Error> {
    let gone = || bad("config", format!("no configuration {}", p.config));
    let n: usize = n.parse().map_err(|_| gone())?;
    let disk = read_disk(&p.root).await?;
    let (file, error) = disk.launch;
    if let Some(e) = error {
        return Err(err(format!(
            "{}:{}:{}: {}",
            e.path, e.line, e.col, e.message
        )));
    }
    let f = file.ok_or_else(gone)?;
    let compound = f.compounds.get(n).cloned().ok_or_else(gone)?;
    let members = launch::compound_members(&compound, &f.configs).map_err(err)?;
    let answers: HashMap<String, String> = p
        .inputs
        .iter()
        .map(|a| (a.id.clone(), a.value.clone()))
        .collect();
    let mut needs: Vec<Value> = vec![];
    for &i in &members {
        let config = launch::for_platform(&f.configs[i], Os::this());
        for need in launch::needs(&config, &f.inputs, &answers).map_err(err)? {
            let j = need_json(&need);
            if !needs.contains(&j) {
                needs.push(j);
            }
        }
    }
    if !needs.is_empty() {
        return Ok(DebugStarted {
            needs: Some(Value::Array(needs)),
            ..DebugStarted::default()
        });
    }
    let vars = vars(front, &p, disk.tasks.as_deref());
    let (steps, _) = task_steps(&p.root, &compound, &vars, &answers, false).await?;
    let watches = run_tasks(front, caller.conn_id, p.terminal, &steps)
        .await
        .map_err(err)?;
    let d = front.debug().debug().map_err(err)?.clone();
    let mut ids: Vec<String> = vec![];
    for &i in &members {
        let one = DebugStart {
            config: format!("launch:{i}"),
            ..p.clone()
        };
        match Box::pin(start(front, caller, one)).await {
            Ok(DebugStarted {
                session: Some(id), ..
            }) => ids.push(id),
            other => {
                for id in &ids {
                    annall::done(
                        d.control(
                            id,
                            Op::Stop {
                                kill_debuggee: None,
                            },
                        )
                        .await,
                        "wire",
                    );
                }
                return match other {
                    Err(e) => Err(e),
                    Ok(_) => Err(err(format!(
                        "compound {}: {} did not start",
                        text(&compound, "name"),
                        text(&f.configs[i], "name")
                    ))),
                };
            }
        }
    }
    keep_watches(&d, ids.clone(), watches);
    if launch::stop_all(&compound) && ids.len() > 1 {
        let ids = ids.clone();
        crate::clock::spawn("debug:compound-stop-all", async move {
            let (tx, mut rx) = tokio::sync::mpsc::channel::<()>(ids.len());
            for id in &ids {
                let (d, id, tx) = (d.clone(), id.clone(), tx.clone());
                crate::clock::spawn("debug:compound-member", async move {
                    d.wait_end(&id).await;
                    annall::done(tx.send(()).await, "tx send");
                });
            }
            drop(tx);
            // the first to end stops the rest
            if rx.recv().await.is_some() {
                for id in &ids {
                    annall::done(
                        d.control(
                            id,
                            Op::Stop {
                                kill_debuggee: None,
                            },
                        )
                        .await,
                        "wire",
                    );
                }
            }
        });
    }
    saman::lock(&front.debug().last).insert(p.root.clone(), p.config.clone());
    Ok(DebugStarted {
        session: ids.first().cloned(),
        sessions: ids,
        ..DebugStarted::default()
    })
}

async fn control(front: &dyn Host, p: DebugControl) -> Result<bool, Error> {
    let d = front.debug().debug().map_err(err)?;
    let t = p.thread;
    let op = match (p.op.as_str(), p.granularity.is_some()) {
        ("next", true) => Op::Instruction {
            thread: t,
            step: "next",
        },
        ("step-in", true) => Op::Instruction {
            thread: t,
            step: "in",
        },
        ("step-out", true) => Op::Instruction {
            thread: t,
            step: "out",
        },
        (op, _) => control_op(op, t)?,
    };
    d.control(&p.session, op).await.map_err(err)?;
    Ok(true)
}

fn control_op(op: &str, t: Option<i64>) -> Result<Op, Error> {
    Ok(match op {
        "continue" => Op::Continue { thread: t },
        "pause" => Op::Pause { thread: t },
        "next" => Op::Next { thread: t },
        "step-in" => Op::StepIn { thread: t },
        "step-out" => Op::StepOut { thread: t },
        "restart" => Op::Restart,
        "stop" => Op::Stop {
            kill_debuggee: None,
        },
        "stop-and-kill" => Op::Stop {
            kill_debuggee: Some(true),
        },
        "disconnect" => Op::Disconnect,
        other => return Err(bad("op", format!("no control {other}"))),
    })
}

async fn select(front: &dyn Host, p: DebugSelect) -> Result<bool, Error> {
    let d = front.debug().debug().map_err(err)?;
    d.control(
        &p.session,
        Op::Select {
            thread: p.thread,
            frame: p.frame,
        },
    )
    .await
    .map_err(err)?;
    Ok(true)
}

/// The user took trust back (`agents/trust-folder`): every session, what-if fork, replayed run and bisect of a folder
/// that is no longer trusted stops.
pub async fn stop_untrusted(front: &dyn Host) {
    if let Some(forks) = front.debug().forks.get() {
        for root in forks.roots() {
            if !front.trusted(Path::new(&root)).await {
                forks.stop_root(&root).await;
            }
        }
    }
    for root in front.debug().bisects.roots() {
        if !front.trusted(Path::new(&root)).await {
            front.debug().bisects.cancel_root(&root);
        }
    }
    let Ok(d) = front.debug().debug() else {
        return;
    };
    for (id, root) in d.session_roots() {
        if !front.trusted(Path::new(&root)).await {
            annall::done(
                d.control(
                    &id,
                    Op::Stop {
                        kill_debuggee: None,
                    },
                )
                .await,
                "wire",
            );
        }
    }
}

fn bp_op(o: DebugBreakpointOp) -> Result<BpOp, Error> {
    let id = |o: &DebugBreakpointOp| o.id.ok_or_else(|| bad("op.id", "required"));
    Ok(match o.op.as_str() {
        "add" => BpOp::Add {
            path: o.path.clone().unwrap_or_default(),
            line: o.line.unwrap_or(1),
            column: o.column.map(|c| Col { chars: c, utf16: c }),
            enabled: o.enabled.unwrap_or(true),
            condition: o.condition,
            hit: o.hit,
            log: o.log,
        },
        "remove" => BpOp::Remove { id: id(&o)? },
        "edit" => BpOp::Edit {
            id: id(&o)?,
            enabled: o.enabled,
            condition: o.condition,
            hit: o.hit,
            log: o.log,
        },
        "move" => BpOp::Move {
            id: id(&o)?,
            line: o.line.unwrap_or(1),
            column: o.column.map(|c| Col { chars: c, utf16: c }),
        },
        "add-function" => BpOp::AddFunction {
            name: o.name.unwrap_or_default(),
            condition: o.condition,
        },
        "remove-function" => BpOp::RemoveFunction {
            name: o.name.unwrap_or_default(),
        },
        "trigger" => BpOp::Trigger {
            id: id(&o)?,
            by: o.triggered_by,
        },
        other => return Err(bad("op.op", format!("no breakpoint operation {other}"))),
    })
}

async fn breakpoints(
    front: &dyn Host,
    mut p: DebugBreakpoints,
) -> Result<DebugBreakpointsView, Error> {
    let d = front.debug().debug().map_err(err)?;
    if p.kind.as_deref() == Some("instruction") {
        return instruction_breakpoints(d, p).await;
    }
    // the Run and Debug view's ops over many breakpoints; the answer is PATH's view as for no op
    match p.op.as_ref().map(|o| o.op.as_str()) {
        Some("filter") => {
            if let Some(o) = p.op.take() {
                let (adapter, name) = (o.adapter.unwrap_or_default(), o.name.unwrap_or_default());
                if let Some(c) = &o.condition {
                    d.set_filter_condition(&p.root, &adapter, &name, c).await;
                }
                // a condition alone leaves the filter on or off as it is
                if let Some(on) = o.enabled.or(o.condition.is_none().then_some(true)) {
                    d.set_filter(&p.root, &adapter, &name, on).await;
                }
            }
        }
        Some("enable-all") => {
            let on = p.op.take().and_then(|o| o.enabled).unwrap_or(true);
            d.all_breakpoints(&p.root, false, on).await;
        }
        Some("toggle-all") => {
            p.op = None;
            d.toggle_all_breakpoints(&p.root).await;
        }
        Some("remove-all") => {
            p.op = None;
            d.all_breakpoints(&p.root, true, false).await;
        }
        _ => {}
    }
    let mut op = p.op.map(bp_op).transpose()?;
    // a column in characters becomes the adapters' UTF-16 one from the line's text on disk
    let at = match &mut op {
        Some(BpOp::Add {
            path,
            line,
            column: Some(c),
            ..
        }) => Some((path.clone(), *line, c)),
        Some(BpOp::Move {
            id,
            line,
            column: Some(c),
        }) => d
            .breakpoint_path(&p.root, *id)
            .await
            .map(|path| (path, *line, c)),
        _ => None,
    };
    if let Some((path, line, c)) = at {
        let text = line_text(path, line).await;
        *c = col_of(text.as_deref(), c.chars);
    }
    let existing = match &op {
        Some(BpOp::Add {
            path, line, column, ..
        }) => Some((path.clone(), *line, column.map(|c| c.chars))),
        _ => None,
    };
    let mut v = d.breakpoints(&p.root, op, p.path.as_deref()).await;
    // adding a breakpoint that is there names that one
    if let Some((path, line, column)) = existing
        && v.get("added").is_none()
        && let Some(id) = d.breakpoint_at(&p.root, &path, line, column).await
    {
        v["added"] = json!(id);
    }
    serde_json::from_value(v).map_err(|e| err(e.to_string()))
}

/// A session's instruction breakpoints: the op (`add-instruction`, `remove-instruction`, `edit-instruction`), the view.
async fn instruction_breakpoints(
    d: &Debug,
    p: DebugBreakpoints,
) -> Result<DebugBreakpointsView, Error> {
    let session = p.session.unwrap_or_default();
    let op = p.op.map(|o| match o.op.as_str() {
        "add-instruction" => InstrOp::Add {
            instruction: o.instruction.unwrap_or_default(),
            offset: o.offset,
            condition: o.condition,
            hit: o.hit,
        },
        "remove-instruction" => InstrOp::Remove {
            n: o.id.unwrap_or_default(),
        },
        _ => InstrOp::Edit {
            n: o.id.unwrap_or_default(),
            enabled: o.enabled,
            condition: o.condition,
            hit: o.hit,
        },
    });
    let v = d.instruction_breakpoints(&session, op).await.map_err(err)?;
    serde_json::from_value(v).map_err(|e| err(e.to_string()))
}

/// Hot reload: the saved file's functions into the stopped Python program (`super::hot_reload`).
async fn hot_reload(front: &dyn Host, p: DebugHotReload) -> Result<DebugHotReloaded, Error> {
    let d = front.debug().debug().map_err(err)?;
    let v = super::hot_reload::hot_reload(d, &p.session, &p.path)
        .await
        .map_err(err)?;
    serde_json::from_value(v).map_err(|e| err(e.to_string()))
}

/// The disassembly view's instructions: the adapter's `disassemble` (symbols resolved), its fields as the view
/// names them; refused when it has none.
async fn disassemble(front: &dyn Host, p: DebugDisassemble) -> Result<DebugDisassembly, Error> {
    let d = front.debug().debug().map_err(err)?;
    let (h, caps) = d.handle_caps(&p.session).map_err(err)?;
    if caps
        .get("supportsDisassembleRequest")
        .and_then(Value::as_bool)
        != Some(true)
    {
        return Err(err("this adapter cannot disassemble"));
    }
    let b = h
        .request(
            "disassemble",
            json!({
                "memoryReference": p.reference,
                "offset": p.offset.unwrap_or(0),
                "instructionOffset": p.instruction_offset.unwrap_or(0),
                "instructionCount": p.count,
                "resolveSymbols": true,
            }),
        )
        .await
        .map_err(err)?;
    let text = |i: &Value, k: &str| i.get(k).and_then(Value::as_str).map(str::to_owned);
    let line = |i: &Value, k: &str| {
        i.get(k)
            .and_then(Value::as_u64)
            .and_then(|l| u32::try_from(l).ok())
    };
    let instructions = b
        .get("instructions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|i| DisassembledInstruction {
            address: text(i, "address").unwrap_or_default(),
            bytes: text(i, "instructionBytes"),
            instruction: text(i, "instruction").unwrap_or_default(),
            symbol: text(i, "symbol"),
            path: i
                .get("location")
                .and_then(|l| l.get("path"))
                .and_then(Value::as_str)
                .map(str::to_owned),
            line: line(i, "line"),
            end_line: line(i, "endLine"),
        })
        .collect();
    Ok(DebugDisassembly { instructions })
}

/// Line LINE (1-based) of file PATH, read off the hub's workers; none when it cannot be read.
async fn line_text(path: String, line: u32) -> Option<String> {
    crate::clock::blocking(move |b| {
        let text = eitri::fs::read_to_string(b, &path).ok()?;
        text.lines()
            .nth(line.saturating_sub(1) as usize)
            .map(str::to_owned)
    })
    .await
    .ok()
    .flatten()
}

/// The Debug Console's completions: the column turned into the adapter's UTF-16 one (1-based), the targets' spans
/// back into 0-based characters.
async fn completions(front: &dyn Host, p: DebugCompletions) -> Result<DebugCompletionList, Error> {
    let d = front.debug().debug().map_err(err)?;
    let (h, caps) = d.handle_caps(&p.session).map_err(err)?;
    if caps
        .get("supportsCompletionsRequest")
        .and_then(Value::as_bool)
        != Some(true)
    {
        return Ok(DebugCompletionList { targets: vec![] });
    }
    let text = Some(p.text.as_str());
    let mut args = json!({"text": p.text, "column": col_of(text, p.column + 1).utf16});
    if let Some(fr) = p.frame.or_else(|| d.stop_of(&p.session).map(|s| s.frame)) {
        args["frameId"] = json!(fr);
    }
    let b = h.request("completions", args).await.map_err(err)?;
    let targets = b
        .get("targets")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|t| {
            let num = |k: &str| t.get(k).and_then(Value::as_u64).map(|n| n as u32);
            let s = |k: &str| t.get(k).and_then(Value::as_str).map(str::to_owned);
            let start = num("start").map(|st| chars_of(text, st));
            Some(CompletionTarget {
                label: s("label")?,
                text: s("text"),
                ty: s("type"),
                start: start.map(|c| c - 1),
                length: num("length")
                    .zip(num("start"))
                    .map(|(len, st)| chars_of(text, st + len) - chars_of(text, st)),
            })
        })
        .collect();
    Ok(DebugCompletionList { targets })
}

/// The memory view's read: the adapter's `readMemory`, refused when it has none.
async fn read_memory(front: &dyn Host, p: DebugReadMemory) -> Result<DebugMemory, Error> {
    let d = front.debug().debug().map_err(err)?;
    let (h, caps) = d.handle_caps(&p.session).map_err(err)?;
    if caps
        .get("supportsReadMemoryRequest")
        .and_then(Value::as_bool)
        != Some(true)
    {
        return Err(err("this adapter cannot read memory"));
    }
    let b = h
        .request(
            "readMemory",
            json!({"memoryReference": p.reference, "offset": p.offset.unwrap_or(0), "count": p.count}),
        )
        .await
        .map_err(err)?;
    Ok(DebugMemory {
        address: b
            .get("address")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        data: b
            .get("data")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        unreadable: b
            .get("unreadableBytes")
            .and_then(Value::as_u64)
            .filter(|n| *n > 0),
    })
}

/// The memory view's write: the adapter's `writeMemory`, refused when it has none.
async fn write_memory(front: &dyn Host, p: DebugWriteMemory) -> Result<DebugMemoryWritten, Error> {
    let d = front.debug().debug().map_err(err)?;
    let (h, caps) = d.handle_caps(&p.session).map_err(err)?;
    if caps
        .get("supportsWriteMemoryRequest")
        .and_then(Value::as_bool)
        != Some(true)
    {
        return Err(err("this adapter cannot write memory"));
    }
    let mut args =
        json!({"memoryReference": p.reference, "offset": p.offset.unwrap_or(0), "data": p.data});
    if let Some(a) = p.allow_partial {
        args["allowPartial"] = json!(a);
    }
    let b = h.request("writeMemory", args).await.map_err(err)?;
    Ok(DebugMemoryWritten {
        offset: b.get("offset").and_then(Value::as_i64),
        written: b.get("bytesWritten").and_then(Value::as_u64),
    })
}

/// Inline breakpoints: where on PATH's LINE SESSION's adapter can stop (`breakpointLocations`), in characters.
async fn breakpoint_locations(
    front: &dyn Host,
    p: DebugBreakpointLocations,
) -> Result<DebugBreakpointLocationsList, Error> {
    let d = front.debug().debug().map_err(err)?;
    let found = d
        .breakpoint_locations(&p.session, &p.path, p.line)
        .await
        .map_err(err)?;
    let mut locations = vec![];
    for l in found {
        let num = |k: &str| l.get(k).and_then(Value::as_u64).map(|n| n as u32);
        let Some(line) = num("line") else { continue };
        let end_line = num("endLine");
        let text = line_text(p.path.clone(), line).await;
        let end_text = match end_line {
            Some(e) if e != line => line_text(p.path.clone(), e).await,
            _ => text.clone(),
        };
        locations.push(BreakpointLocation {
            line,
            column: num("column")
                .map(|c| chars_of(text.as_deref(), c))
                .unwrap_or(1),
            end_line,
            end_column: num("endColumn").map(|c| chars_of(end_text.as_deref(), c)),
        });
    }
    Ok(DebugBreakpointLocationsList { locations })
}

/// `debug/data-breakpoint`: a session's data breakpoints (stop when a value changes): `add` watches variable NAME of
/// the container REFERENCE.
async fn data_breakpoint(
    front: &dyn Host,
    p: DebugDataBreakpoint,
) -> Result<DebugDataBreakpoints, Error> {
    let d = front.debug().debug().map_err(err)?;
    let session = p.session.unwrap_or_default();
    let breakpoints = match p.op.as_str() {
        "add" => {
            let (reference, name) = p
                .reference
                .zip(p.name)
                .ok_or_else(|| err("no variable to watch"))?;
            d.add_data_breakpoint(&session, reference, &name, p.access_type)
                .await
        }
        "remove" => {
            d.remove_data_breakpoint(&session, p.data_id.as_deref().unwrap_or_default())
                .await
        }
        _ => d.data_breakpoints(&session),
    }
    .map_err(err)?;
    Ok(DebugDataBreakpoints {
        session,
        breakpoints,
    })
}

async fn run_to_cursor(front: &dyn Host, p: DebugRunToCursor) -> Result<bool, Error> {
    front
        .debug()
        .debug()
        .map_err(err)?
        .run_to_cursor(&p.session, &p.path, p.line)
        .await
        .map_err(err)?;
    Ok(true)
}

/// A frame's source with no file: its text from the adapter.
async fn source(front: &dyn Host, p: DebugSource) -> Result<DebugSourceText, Error> {
    let v = front
        .debug()
        .debug()
        .map_err(err)?
        .source(&p.session, p.reference)
        .await
        .map_err(err)?;
    serde_json::from_value(v).map_err(|e| err(e.to_string()))
}

/// Debug: Install Adapter: P's adapter from its `:install` entry, into the tools folder.
async fn install_adapter(front: &dyn Host, p: DebugInstall) -> Result<String, Error> {
    let table = table(&languages(front), &p.adapters)?;
    let a = table
        .by_id(&p.adapter)
        .ok_or_else(|| bad("adapter", format!("no adapter {}", p.adapter)))?;
    let entry = a.install.as_ref().ok_or_else(|| {
        err(format!(
            "drgnx cannot install {}: add it yourself (the setting debug.adapters)",
            a.name
        ))
    })?;
    let plan = super::install::plan(entry, &super::install::platform_key()).map_err(err)?;
    super::install::install(
        &plan,
        &tools_dir(front),
        &super::install::Source::Https,
        &front.shell_env().vars_os(),
    )
    .await
    .map_err(err)
}

fn answer<T: serde::Serialize>(r: Result<T, Error>) -> Result<Value, Error> {
    r.map(|v| json!(v))
}

/// P served by the debug methods, or handed back (not one of theirs).
pub async fn serve(
    front: &dyn Host,
    caller: &Caller,
    p: Params,
) -> Result<Result<Value, Error>, Box<Params>> {
    Ok(match p {
        Params::DebugConfigs(p) => answer(configs(front, p).await),
        Params::DebugStart(p) => answer(start(front, caller, p).await),
        Params::DebugControl(p) => answer(control(front, p).await),
        Params::DebugSelect(p) => answer(select(front, p).await),
        Params::DebugInstall(p) => answer(install_adapter(front, p).await),
        Params::DebugSource(p) => answer(source(front, p).await),
        Params::DebugBreakpointLocations(p) => answer(breakpoint_locations(front, p).await),
        Params::DebugCompletions(p) => answer(completions(front, p).await),
        Params::DebugDisassemble(p) => answer(disassemble(front, p).await),
        Params::DebugHotReload(p) => answer(hot_reload(front, p).await),
        Params::DebugReadMemory(p) => answer(read_memory(front, p).await),
        Params::DebugWriteMemory(p) => answer(write_memory(front, p).await),
        Params::DebugBreakpoints(p) => answer(breakpoints(front, p).await),
        Params::DebugRunToCursor(p) => answer(run_to_cursor(front, p).await),
        Params::DebugDataBreakpoint(p) => answer(data_breakpoint(front, p).await),
        other => return Err(Box::new(other)),
    })
}

/// A start's task STEPS: with a frame (TAB) each in a terminal tab of connection CONN's editor, shown to it
/// (`debug-terminal`); else captured.  Either runs with the user's rights and the shell's environment, as before.
/// Background steps are always captured (the hub reads their output for the end pattern): their watches are the
/// answer.
async fn run_tasks(
    front: &dyn Host,
    conn: u64,
    tab: bool,
    steps: &[super::tasks::Step],
) -> villa::Result<Vec<super::tasks::Watch>> {
    let env = front.shell_env().vars_os();
    let mut watches = vec![];
    for chunk in steps.chunk_by(|a, b| a.background.is_some() == b.background.is_some()) {
        if !tab || chunk[0].background.is_some() {
            watches.extend(super::tasks::run(chunk, &env).await?);
            continue;
        }
        let door = front.terminals();
        let editors = front.sink();
        super::tasks::run_in(chunk, &*door, conn, &move |s, o| {
            super::show_terminal(
                &*editors,
                conn,
                json!({"term": o.term, "view": o.view, "task": s.label, "editor": o.editor}),
            );
        })
        .await?;
    }
    Ok(watches)
}

/// Background tasks WATCHES run while sessions IDS do: their output goes to the sessions' Debug Console, and they
/// end once every one of those sessions has.
fn keep_watches(d: &Debug, ids: Vec<String>, watches: Vec<super::tasks::Watch>) {
    if watches.is_empty() {
        return;
    }
    let d = d.clone();
    for w in &watches {
        let (d, ids) = (d.clone(), ids.clone());
        w.listen(Box::new(move |line: &str| {
            for id in &ids {
                d.console_say(id, line, "console");
            }
        }));
    }
    crate::clock::spawn("debug:background-tasks", async move {
        for id in &ids {
            d.wait_end(id).await;
        }
        drop(watches);
    });
}
