//! The command line (lexopt): `ratatoskr serve [--foreground] [--parent-pid PID] [--supervisor none|self|launchd]`,
//! `ensure`, `stop`, `status`, `doctor`, `restart`, `version [--json]`, `methods --json|--markdown`,
//! `sandbox check`, `sandbox-inner …`, `relay …` and `browser-host …` (the sandbox's inner helper, its relay and its
//! browser host, their arguments taken raw), `mcp-bridge --socket PATH | --outside --kind KIND [--cwd DIR]` (an agent's
//! coordination tools over stdio), `embed-worker …` (Hrafn's embed worker), and with the `test-hooks` feature
//! `sandbox run …`.  A line that does not parse exits 2 (`stofn::exit::Exit::Usage`).

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

pub const USAGE: &str = "usage: drgnx [PATH] [--wait]   (open the editor; it returns when the window is open, --wait: when it ends)\n\
    \x20      drgnx serve [--foreground] [--parent-pid PID] [--supervisor none|self|launchd]\n\
    \x20      drgnx ensure [--timeout SECS]\n\
    \x20      drgnx stop [--timeout SECS]\n\
    \x20      drgnx status [--json]\n\
    \x20      drgnx doctor [--json]\n\
    \x20      drgnx restart\n\
    \x20      drgnx debug stacks   (a hub that stopped answering: it writes its threads, lock and tasks to a file in its log folder)\n\
    \x20      drgnx debug memory [--json]   (what the hub, the search and the runners' service say of their memory)\n\
    \x20      drgnx version [--json] | --manifest DIR   (the build's numbers; write DIR/manifest.json)\n\
    \x20      drgnx update [--commit C | --from DIR] [--force] [--accept-loss] [--wait MIN] [--stop-unread] [--runners now|later] [--json]\n\
    \x20      drgnx update --back [--accept-loss] [--wait MIN] [--stop-unread] [--runners now|later] [--json]   (install a build; back: the previous one)\n\
    \x20      drgnx methods --json|--markdown\n\
    \x20      drgnx eval tokens tasks [DIR] | report FILE... | claude --tasks N --model M --profile-fallback P --profile-drgnx P [--repo DIR] [--keys-fd N] [--live]\n\
    \x20          (agents with and without drgnx's tools, each task a session of the hub; --live: your subscription, by hand only)\n\
    \x20      drgnx sandbox-inner --spec-fd 3 -- CMD...   (the sandbox's inner helper; run by the sandbox only)\n\
    \x20      drgnx relay --parent-pid PID [--ready-fd N] PORT=SOCKET...   (the sandbox's relay; run by the sandbox only)\n\
    \x20      drgnx browser-host --hub-fd 3 --ready-fd 4 --program P --dir D --web-port N [--max-message B]\n\
    \x20          [--headless-shell|--full]   (Chromium over a pipe for the hub; run by the sandbox only)\n\
    \x20      drgnx sandbox check [--json] [--tier full|reduced]   (does the job sandbox start here?)\n\
    \x20      drgnx graph export|import|backup|revert|excise|scrub|grants|sql|compact|proposed ...   (the store, from a terminal)\n\
    \x20      drgnx job propose PLAN [--repo DIR] [--budget USD] [--auto] [--json]   (plan runs, from a terminal)\n\
    \x20      drgnx job approve ID [--budget USD] | status [ID] | stop ID | resume ID [--budget USD]   [--json]\n\
    \x20      drgnx browser install [--version V] | list   [--json]   (the agent browser: a pinned download; what sessions get)\n\
    \x20      drgnx machines report --machine M --ttl SECS [--json FILE|-]   (a machine's slots, from jobq)\n\
    \x20      drgnx runner list [--json] | add HOST --trust T [--name N] [--role dedicated|shared] [--accept A] [--root DIR] [--prefix P]\n\
    \x20          | check NAME | bench NAME | upgrade NAME | trust NAME T | unbench NAME | remove NAME [--yes] | audit   (the runners)\n\
    \x20      drgnx runner pause NAME | resume NAME   (no new job there and its health checks wait, until resume; NAME local: this machine)\n\
    \x20      drgnx runner feature NAME F on|off --project P   (a runner's opt-in for a project; NAME local: this machine)\n\
    \x20      drgnx jobs [--once] [--wide]   (the runners' live jobs and each machine; --wide: the terms of free for jobs)\n\
    \x20      drgnx jobs why J | log J [-f] | stop J | history JOB | peaks [JOB] [--top N] [--cursor C] [--over SIZE] | disk [--days N]\n\
    \x20      drgnx jobs check WORKTREE [tag=NAME] [STAGE[@PRIORITY]...] [--wait|--detach] [--out DIR] [--fresh] [--role gate] [--image NAME] [--priority urgent|gate|author|background]\n\
    \x20      drgnx jobs green WORKTREE|COMMIT [--run [--wait]] [--tag T] [--role author|gate]   (exit 0: every gate unit has a pass record; 1: MISSING lines)\n\
    \x20      drgnx jobs run [--light] [--machine M] [--mem SIZE] [--wall MIN] [--feature F]... --image NAME -- CMD...\n\
    \x20      drgnx jobs pin add|rm ID | pin list | artifacts [--kind K] | records prune | records forget STAGE [--project P] | retire NAME...\n\
    \x20      drgnx jobs pack show [--json] [--overlay DIR] [WORKTREE] | pack lint FILE | pack schema   (the project file)\n\
    \x20      drgnx jobs project add PATH [--name N] | project list | project remove ID | project send ID heavy|all|none   (the registered repositories)\n\
    \x20      drgnx jobs move J --machine M | start J --force   (place a waiting job; start it past the soft holds)\n\
    \x20      drgnx jobs allow PROJECT CLASS [VALUE] [--rm]   (a project's image, tool, host, net or build-net allow-list)\n\
    \x20      drgnx packs check DIR [--builtin] [--other DIR]...   (check a language pack)\n\
    \x20      drgnx packs sync --builtin OUT [--sources DIR] [PACK...] | pin REPO COMMIT [--src DIR] | translate PACKDIR OUT   (the pack job; pin a grammar; the generic mode's queries)\n\
    \x20      drgnx packs list [--json] | add FOLDER|ADDRESS[@COMMIT] [--yes] | remove NAME   (language packs, through the hub)\n\
    \x20      drgnx packs install [PACK...]   (build the hub's grammars: symbols and outlines need them)\n\
    \x20      drgnx plugins install PATH [--replace] | list [--json] | remove NAME   (plugins; approve them in drgnx)\n\
    \x20      drgnx services restart NAME   (start a process of the hub again)\n\
    \x20      drgnx search index ROOT [--rebuild] [--now]   (build or rebuild a project's code index)\n\
    \x20      drgnx search query ROOT QUESTION... [-k N] [--scope code|tests|docs|all|auto] [--json]\n\
    \x20      drgnx search download MODEL [--consent-bytes N]   (without N: lists every file, the total and the command; with N: consent, and start it)\n\
    \x20      drgnx search model import MODEL FROM   (install a model from a folder on this machine: the air-gapped install)\n\
    \x20      drgnx search list [--json] | status [ROOT] [--json] | pause|resume|stop ROOT|--all | delete ROOT [--yes]\n\
    \x20          (every root's index; pause, resume, stop or delete one)\n\
    \x20      drgnx embed serve --listen ADDR:PORT [--plain] [--no-embed] | --stop | --new-token\n\
    \x20          (serve this machine's vectors to others: the vector protocol v1)\n\
    \x20      drgnx mcp-bridge --socket PATH   (an agent's coordination tools: stdio to its session's mcp.sock)\n\
    \x20      drgnx mcp-bridge --outside --kind KIND [--cwd DIR]   (an agent outside drgnx: stdio to the hub)\n\
    \x20      drgnx outside bind --kind K --root DIR --role manager|worker|chat | unbind ID | list   [--json]\n\
    \x20          (the outside agents you bind to a role in a project)\n\
    \x20      drgnx agents setup [--kind claude|opencode|zed] [--project DIR | --user] [--check] [--remove] [--yes]\n\
    \x20          (the MCP servers, the hook, the skills and the rules an agent CLI needs to use drgnx's tools)\n\
    \x20      drgnx agents hook EVENT [--kind K] [--project DIR] | stats [--since D] [--json]   (the agent hooks: pre-bash, post-bash, pre-edit, post-edit, pre-monitor, pre-grep, stop, session-end)\n\
    \x20      drgnx settings get KEY [--project DIR] [--json]   (a setting's value, where it comes from, every level that sets it)\n\
    \x20      drgnx settings set KEY VALUE --level user|machine|project|project-local [--project DIR] [--json]\n\
    \x20      drgnx trust add PATH | remove PATH | list   [--json]   (the folders you trust: a chat's git reads count as reads only there)\n\
    \x20      drgnx transcripts clean [--apply --count N] [--json]   (take the text of private files out of old saved conversations; without --apply only count)\n\
    \x20      drgnx servers [list] | allow [--yes] | start ROOT SERVER | stop ROOT SERVER | limit SERVER MIB   [--json]\n\
    \x20          (the language servers: which run, what each needs, whether they may run here)\n\
    \x20      drgnx card list [--open] | settle CARD CHOICE   (answer what agents ask: work op=ask, escalate, access, changes)\n\
    \x20      drgnx message send TO TEXT | reply ID TEXT   (write to an agent as the user)\n\
    \x20      drgnx task list|ready|show ...   (read the tracker's tasks)\n\
    \x20      drgnx task status ID STATUS | plan status PLAN TASK STATUS   (set a task's status: the user closes tasks)\n\
    \x20      drgnx task approve ID spec|plan   (approve a task's spec or plan: the task moves on)\n\
    \x20      drgnx embed-worker --model ID --dir D --device auto|cpu --device-cache FILE [--threads N] [--idle-ms N]\n\
    \x20          (Hrafn's embed worker; run by the hub only)\n\
    \x20      drgnx recording lint DIR...   (the secret lint over recorded runs: bin/drgnx record lint)\n\
    \x20      drgnx recording list --root DIR [--sizes] [--json] | pin NAME | unpin NAME   (the recordings the disk register counts)\n\
    \x20      drgnx recording start NAME [--cap-usd N] [--cap-weekly P] [--max-minutes M] [--root DIR] [--mock]\n\
    \x20          (a hub on a fresh root in record mode; the run is in the recordings folder)\n\
    \x20      drgnx recording stop NAME   (end that hub: the manifest, the lint and report.md)\n\
    \x20      drgnx recording export NAME --to DIR [--hooks SRC]   (a run, or a folder of hook payloads, as a repository fixture)\n\
    \x20      drgnx store reset NAME [--yes] | restore NAME FILE [--yes]   (a store file: back it up, then make it again or put a copy in place; no hub may run)\n\
    \x20      drgnx store plan [--json] | apply [--accept-loss] [--json]   (what each store file does at this build: read-only; apply is the update's step)\n\
    \x20      drgnx sandbox run --spec FILE --result FILE [--tier full|reduced] [--bwrap PATH]\n\
    \x20          [--pause-before-spawn FIFO] [--landlock-omit PATH]... [--landlock-abi-cap N] [--settings-guards]\n\
    \x20          [--browser-probe ARG]... -- CMD...   (test builds only)";

pub use crate::supervise::{ENSURE_TIMEOUT, STOP_TIMEOUT};

#[derive(Debug, PartialEq)]
pub enum Command {
    Serve(ServeArgs),
    Version {
        json: bool,
    },
    /// `version --manifest DIR`: write `manifest.json` for the build in DIR (`bin/`, `bundle/`), from this binary's own
    /// numbers (`crate::update::manifest`).
    VersionManifest {
        dir: PathBuf,
    },
    /// `version --stamp SRC --out DST --commit C --build-id N [--checkout P]`: DST is SRC with the stamp written
    /// (`crate::stamp`): what the install stage does to the binary it ships.
    VersionStamp {
        src: PathBuf,
        out: PathBuf,
        commit: String,
        build_id: String,
        checkout: String,
    },
    /// `update …`: the install of a new build (`crate::update`).
    Update(crate::update::Args),
    /// The registry in code: its JSON, or its Markdown table.
    Methods {
        markdown: bool,
    },
    /// Ping; start a hub when nothing answers; wait for it.
    Ensure {
        timeout: Duration,
    },
    /// End the hub.
    Stop {
        timeout: Duration,
    },
    Status {
        json: bool,
    },
    /// The machine's report: JSON with `--json` (the editor's doctor), else a few lines of text.
    Doctor {
        json: bool,
    },
    /// `eval tokens …`: the token benchmark of agents with and without drgnx's tools (agent workbench Task 31).
    Eval(EvalArgs),
    /// `sandbox check`: whether the job sandbox starts here, the real invocation as the probe.
    SandboxCheck(SandboxCheckArgs),
    /// Ask the running hub to restart (the editor's Hub: Restart Now).
    Restart,
    /// `debug stacks`: ask the running hub, by a signal and never its socket, to write a dump of its own state
    /// (`crate::stacks_cli`).
    DebugStacks,
    /// `debug memory`: what each process of the hub says of its memory, on its control socket (`crate::heap_cli`).
    DebugMemory {
        json: bool,
    },
    /// The sandbox's inner helper (`gleipnir::inner::inner_main`): every argument after the command is its own,
    /// untouched. `main` runs it before any thread or runtime exists.
    SandboxInner {
        args: Vec<OsString>,
    },
    /// The sandbox's relay (`gleipnir::net::relay::main`), its arguments untouched. It builds its own runtime.
    Relay {
        args: Vec<OsString>,
    },
    /// The browser host (`kanna::host`), its arguments untouched: Chromium over a pipe, inside a session's
    /// sandbox. It builds no runtime.
    BrowserHost {
        args: Vec<OsString>,
    },
    /// `sandbox run` (test-hooks only): one command under the sandbox, for the escape rows.
    #[cfg(feature = "test-hooks")]
    SandboxRun(SandboxRunArgs),
    /// `debug-mock SCRIPT.json` (test-hooks only): the mock debug adapter on stdio (`vor::mock`), for the `debug/*`
    /// conformance rows and ERT.
    #[cfg(feature = "test-hooks")]
    DebugMock {
        script: OsString,
    },
    /// `debug-lsp-mock MODE [ARG]` (test-hooks only): a language server that opens a DAP server, for the `lsp-command` tests.
    #[cfg(feature = "test-hooks")]
    DebugLspMock {
        mode: String,
        arg: Option<String>,
    },
    /// `mcp-bridge`: an agent's stdio MCP server, copied to the hub (`crate::bridge`).
    McpBridge(BridgeArgs),
    /// `graph …`: the store's commands, a client of the running hub (`crate::graph_cli`).
    Graph(crate::graph_cli::GraphCommand),
    /// `outside bind|unbind|list`: the user's bindings of outside agents, a client of the running hub
    /// (`crate::outside_cli`).
    Outside(crate::outside_cli::OutsideCommand),
    /// `change edit|patch` and `tx check|commit|discard|rebase|status`: the user's door to an agent session's overlay, a
    /// client of the running hub (`crate::workbench_cli`).
    Workbench(crate::workbench_cli::WorkbenchCommand),
    /// `agents hook EVENT|stats` and `agents setup`: the agent kit for agent CLIs outside drgnx
    /// (`crate::agents_cli`).
    Agents(crate::agents_cli::AgentsCommand),
    /// `setups apply drgnx-process --outside`: the process skills for the agent CLIs outside drgnx
    /// (`crate::setups_cli`).
    Setups(crate::setups_cli::SetupsCommand),
    /// `settings get|set`: the user's door to the settings files, a client of the running hub
    /// (`crate::settings_cli`).
    Settings(crate::settings_cli::SettingsCommand),
    /// `trust add|remove|list`: the user's door to the trusted folders, a client of the running hub
    /// (`crate::trust_cli`).
    Trust(crate::trust_cli::TrustCommand),
    /// `transcripts clean`: the private text taken out of old saved conversations, a client of the running hub
    /// (`crate::transcripts_cli`).
    Transcripts(crate::transcripts_cli::TranscriptsCommand),
    Servers(crate::servers_cli::ServersCommand),
    /// `card|message|task|plan …`: the user's doors to cards, messages and task or plan status
    /// (`crate::door_cli`).
    Door(crate::door_cli::DoorCommand),
    /// `browser install|list`: the agent browser (`crate::browser`).
    Browser(kanna::BrowserCommand),
    /// `job …`: plan runs, a client of the running hub (`crate::job_cli`).
    Job(crate::job_cli::JobCommand),
    /// `jobs …`: the runners' jobs, a client of the running hub (`crate::jobs_cli`).
    Jobs(crate::jobs_cli::JobsCommand),
    /// `machines report …`: a machine's slots, from jobq (`crate::machines_cli`).
    Machines(crate::machines_cli::MachinesCommand),
    /// `runner …`: the runners, a client of the running hub (`crate::runner_cli`).
    Runner(crate::runner_cli::RunnerCommand),
    /// `packs …`: the language pack tools (`crate::packs_cli`).
    Packs(crate::packs_cli::PacksCommand),
    /// `plugins …`: installing plugins (`crate::plugins_cli`).
    Plugins(crate::plugins_cli::PluginsCommand),
    /// `services …`: the processes the hub runs for itself (`crate::services_cli`).
    Services(crate::services_cli::ServicesCommand),
    /// `search …`: Hrafn from a terminal, and the MCP `search` tool on stdio (`crate::search_cli`).
    Search(crate::search_cli::SearchCommand),
    /// `embed serve …`: the vector server, through the running hub (`crate::embed_serve`).
    Embed(crate::embed_serve::EmbedCommand),
    /// `embed-worker …`: Hrafn's embed worker, a child of the hub (`muninn::search::worker`). `main` runs it before
    /// any tokio runtime.
    EmbedWorker(muninn::search::worker::WorkerArgs),
    /// `service NAME DIR SOCKET STORES`: a service of the hub as a process of its own (`holl::service_child`), started by the
    /// hub with its link as descriptor 3, its folder, the path its control socket is beside and the
    /// numbers of the stores (`runstav::stores::Numbers`; with none it does not start). `main` runs it before any
    /// tokio runtime.
    Service {
        name: String,
        dir: PathBuf,
        socket: PathBuf,
        stores: runstav::stores::Numbers,
    },
    /// `hrafn-parse --lib FILE --grammar NAME --sha256 HASH`: a fetched pack's parse worker (`hrafn::chunk::worker`),
    /// framed JSON on stdin and stdout, started by the hub under Gleipnir.
    HrafnParse {
        lib: PathBuf,
        grammar: String,
        sha256: String,
    },
    /// `agy-guard …`: the guard of the keyring entry of an Antigravity session (`crate::agy_guard_cli`), started by the
    /// hub.
    AgyGuard(crate::agy_guard_cli::AgyGuardCommand),
    /// `private-view serve …`: the server of a chat's private view (`crate::private_view_cli`), started by the hub.
    PrivateView(crate::private_view_cli::PrivateViewCommand),
    /// `recording lint DIR…`: the secret lint over recorded runs (`crate::recording_cli`).
    Recording(crate::recording_cli::RecordingCommand),
    /// `store reset|restore …`: the user's door to a store file, with a backup first, never while a hub runs
    /// (`crate::store_cli`).
    Store(crate::store_cli::StoreCommand),
}

/// `mcp-bridge`'s arguments.
#[derive(Debug, PartialEq, Eq)]
pub struct BridgeArgs {
    pub target: BridgeTarget,
    /// `--bridge-backoff-ms N` (test-hooks only): the wait before the first redial, 100 ms otherwise.
    pub backoff_ms: Option<u64>,
    /// `--bridge-give-up-ms N` (test-hooks only): how long without a hub before it exits 1, 10 min otherwise.
    pub give_up_ms: Option<u64>,
}

/// Where `mcp-bridge` connects.
#[derive(Debug, PartialEq, Eq)]
pub enum BridgeTarget {
    /// `--socket PATH`: a session's `mcp.sock` (an absolute path); whoever connects is that session's agent.
    Socket(PathBuf),
    /// `--outside --kind KIND [--cwd DIR] [--tier core|process|full]`: the hub's main socket, as the bridge of an agent
    /// drgnx did not start.  KIND is an `AgentKind`; DIR an absolute local path; TIER how many tools it serves
    /// (`process` when left out).
    Outside {
        kind: String,
        cwd: Option<PathBuf>,
        tier: Option<runstav::methods::mcp::ToolTier>,
    },
}

/// What `eval tokens` was asked. `live` is true only when the user typed `--live`; nothing else sets it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EvalArgs {
    /// `tasks [DIR]`: read every task file of DIR (`test/eval/tokens` by default) and list them.
    Tasks { dir: Option<PathBuf> },
    /// `report FILE...`: the report of the recorded runs in each FILE (a JSON list of runs).
    Report { files: Vec<PathBuf> },
    /// `claude --tasks N --model M [--live]`: the part that runs `claude -p` on the user's subscription.
    Claude {
        tasks: usize,
        model: String,
        /// The agent profile of each arm (the fallback's has no drgnx server and no drgnx hooks).
        profile_fallback: String,
        profile_drgnx: String,
        /// The repository the tasks' commits are in (the current folder by default).
        repo: Option<PathBuf>,
        /// The pipe that hands the provider keys over, as `agents run --keys-fd`.
        keys_fd: Option<i32>,
        live: bool,
    },
}

// `sandbox check`'s and `sandbox run`'s arguments live in `dromi`, which runs them
pub use dromi::SandboxCheckArgs;
#[cfg(feature = "test-hooks")]
pub use dromi::SandboxRunArgs;

/// What restarts a hub that exits 75 (and what `serve` maps its exits for).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Supervisor {
    /// Nothing is said (a test, a unit systemd restarts on its own): 75 is just the exit code.
    #[default]
    None,
    /// `ensure` detached this hub itself: nothing would restart it, so it re-executes itself on a restart.
    SelfDetached,
    /// launchd restarts on every non-zero exit: exits 1, 2 and 3 are mapped to 0 so it never loops on them.
    Launchd,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ServeArgs {
    /// Stay in the foreground (no self-detach; tests and supervisors).
    pub foreground: bool,
    /// End when this process is gone (checked each second); the last `--parent-pid` counts.
    pub parent_pid: Option<u32>,
    pub supervisor: Supervisor,
    /// `--embed-idle-ms N` (test-hooks only): the entity embedder's quiet time before a round, 60 s otherwise.
    pub embed_idle_ms: Option<u64>,
    /// `--agent-socket SID[:JOB]` (test-hooks only, and only with `--foreground`): the hello task serves them.
    pub agent_sockets: Vec<AgentSocket>,
    /// `--gateway-port N` (test-hooks only): the gateway's loopback port, instead of the kept or a free one.
    pub gateway_port: Option<u16>,
    /// `--test-ignore-shutdown` (test-hooks only): `shutdown` is answered and ignored, so `stop` reaches its signal.
    pub ignore_shutdown: bool,
    /// `--test-clock` (test-hooks only): the hub's clock is virtual, moved only by `__test_advance`.
    pub test_clock: bool,
    /// `--test-sequencer` (test-hooks only, and it means `--test-clock`): requests served one at a time in the order of
    /// their `__seq`, and `__test_barrier`.
    pub test_sequencer: bool,
    /// `--test-hold-store` (test-hooks only): at the hub's end, runtime.db's thread is held by a job until SIGUSR1, with
    /// a write queued behind it, so the end can be seen to close the connections first and then write that queue.
    pub test_hold_store: bool,
    /// `--test-hold-stop` (test-hooks only): the hub's end waits for SIGUSR2 before it marks its lock stopping, a stop
    /// slowed as a loaded machine can slow it. It logs `stopping: held before the mark` once it waits (the handler is
    /// in place then), and nothing else ends the wait: no wall delay.
    pub test_hold_stop: bool,
    /// `--test-control-panic` (test-hooks only): the control thread's loop panics, so the process ends with 70.
    pub test_control_panic: bool,
    /// `--test-owned-child` (test-hooks only): the hub spawns one long-lived child of its own at its start and ends it
    /// before its process rows stop, so a test sees the hub's row for it come and go.
    pub test_owned_child: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentSocket {
    pub sid: String,
    pub job: Option<String>,
}

pub fn parse(args: impl IntoIterator<Item = OsString>) -> villa::Result<Command> {
    use lexopt::prelude::*;
    let mut p = lexopt::Parser::from_args(args);
    let e = |e: lexopt::Error| villa::Error::invalid(e.to_string());
    let command = match p.next().map_err(e)? {
        Some(Value(v)) => v.string().map_err(e)?,
        Some(other) => return Err(villa::Error::invalid(other.unexpected().to_string())),
        None => return Err(villa::Error::invalid("a command is needed")),
    };
    match command.as_str() {
        "serve" => {
            let mut a = ServeArgs::default();
            while let Some(arg) = p.next().map_err(e)? {
                match arg {
                    Long("foreground") => a.foreground = true,
                    Long("parent-pid") => {
                        let pid: u32 = p.value().map_err(e)?.parse().map_err(e)?;
                        if pid == 0 {
                            return Err(villa::Error::invalid("--parent-pid takes a pid above 0"));
                        }
                        a.parent_pid = Some(pid);
                    }
                    Long("supervisor") => {
                        a.supervisor = match p.value().map_err(e)?.string().map_err(e)?.as_str() {
                            "none" => Supervisor::None,
                            "self" => Supervisor::SelfDetached,
                            "launchd" => Supervisor::Launchd,
                            other => {
                                return Err(villa::Error::invalid(format!(
                                    "--supervisor takes none, self or launchd, not {other:?}"
                                )));
                            }
                        };
                    }
                    #[cfg(feature = "test-hooks")]
                    Long("embed-idle-ms") => {
                        let ms: u64 = p.value().map_err(e)?.parse().map_err(e)?;
                        if ms == 0 {
                            return Err(villa::Error::invalid(
                                "--embed-idle-ms takes a number above 0",
                            ));
                        }
                        a.embed_idle_ms = Some(ms);
                    }
                    #[cfg(feature = "test-hooks")]
                    Long("agent-socket") => {
                        let v = p.value().map_err(e)?.string().map_err(e)?;
                        a.agent_sockets.push(
                            agent_socket(&v).map_err(|e| villa::Error::invalid(e.to_string()))?,
                        );
                    }
                    #[cfg(feature = "test-hooks")]
                    Long("gateway-port") => {
                        let port: u16 = p.value().map_err(e)?.parse().map_err(e)?;
                        if port == 0 {
                            return Err(villa::Error::invalid(
                                "--gateway-port takes a port above 0",
                            ));
                        }
                        a.gateway_port = Some(port);
                    }
                    #[cfg(feature = "test-hooks")]
                    Long("test-ignore-shutdown") => a.ignore_shutdown = true,
                    #[cfg(feature = "test-hooks")]
                    Long("test-clock") => a.test_clock = true,
                    #[cfg(feature = "test-hooks")]
                    Long("test-sequencer") => {
                        a.test_sequencer = true;
                        a.test_clock = true;
                    }
                    #[cfg(feature = "test-hooks")]
                    Long("test-hold-store") => a.test_hold_store = true,
                    #[cfg(feature = "test-hooks")]
                    Long("test-control-panic") => a.test_control_panic = true,
                    #[cfg(feature = "test-hooks")]
                    Long("test-owned-child") => a.test_owned_child = true,
                    #[cfg(feature = "test-hooks")]
                    Long("test-hold-stop") => a.test_hold_stop = true,
                    other => return Err(villa::Error::invalid(other.unexpected().to_string())),
                }
            }
            if !a.agent_sockets.is_empty() && !a.foreground {
                return Err(villa::Error::invalid("--agent-socket needs --foreground"));
            }
            Ok(Command::Serve(a))
        }
        "ensure" | "stop" => {
            let mut timeout = if command == "ensure" {
                ENSURE_TIMEOUT
            } else {
                STOP_TIMEOUT
            };
            while let Some(arg) = p.next().map_err(e)? {
                match arg {
                    Long("timeout") => {
                        let secs: u64 = p.value().map_err(e)?.parse().map_err(e)?;
                        timeout = Duration::from_secs(secs);
                    }
                    other => return Err(villa::Error::invalid(other.unexpected().to_string())),
                }
            }
            Ok(if command == "ensure" {
                Command::Ensure { timeout }
            } else {
                Command::Stop { timeout }
            })
        }
        "status" => {
            let mut json = false;
            while let Some(arg) = p.next().map_err(e)? {
                match arg {
                    Long("json") => json = true,
                    other => return Err(villa::Error::invalid(other.unexpected().to_string())),
                }
            }
            Ok(Command::Status { json })
        }
        "doctor" => {
            let mut json = false;
            while let Some(arg) = p.next().map_err(e)? {
                match arg {
                    Long("json") => json = true,
                    other => return Err(villa::Error::invalid(other.unexpected().to_string())),
                }
            }
            Ok(Command::Doctor { json })
        }
        "eval" => eval_args(&mut p).map(Command::Eval),
        "restart" => match p.next().map_err(e)? {
            None => Ok(Command::Restart),
            Some(other) => Err(villa::Error::invalid(other.unexpected().to_string())),
        },
        // `debug stacks` (the test-hooks `debug-mock` and `debug-lsp-mock` are their own commands)
        "debug" => match p.next().map_err(e)? {
            Some(Value(v)) if v == "stacks" => match p.next().map_err(e)? {
                None => Ok(Command::DebugStacks),
                Some(other) => Err(villa::Error::invalid(other.unexpected().to_string())),
            },
            Some(Value(v)) if v == "memory" => match p.next().map_err(e)? {
                None => Ok(Command::DebugMemory { json: false }),
                Some(Long("json")) => match p.next().map_err(e)? {
                    None => Ok(Command::DebugMemory { json: true }),
                    Some(other) => Err(villa::Error::invalid(other.unexpected().to_string())),
                },
                Some(other) => Err(villa::Error::invalid(other.unexpected().to_string())),
            },
            Some(other) => Err(villa::Error::invalid(other.unexpected().to_string())),
            None => Err(villa::Error::invalid(
                "the debug commands are `debug stacks` and `debug memory`",
            )),
        },
        "version" => {
            let mut json = false;
            let mut manifest = None;
            let (mut stamp, mut out, mut commit, mut build_id) = (None, None, None, None);
            let mut checkout = String::new();
            while let Some(arg) = p.next().map_err(e)? {
                match arg {
                    Long("json") => json = true,
                    Long("manifest") => manifest = Some(PathBuf::from(p.value().map_err(e)?)),
                    Long("stamp") => stamp = Some(PathBuf::from(p.value().map_err(e)?)),
                    Long("out") => out = Some(PathBuf::from(p.value().map_err(e)?)),
                    Long("commit") => commit = Some(p.value().map_err(e)?.string().map_err(e)?),
                    Long("build-id") => build_id = Some(p.value().map_err(e)?.string().map_err(e)?),
                    Long("checkout") => checkout = p.value().map_err(e)?.string().map_err(e)?,
                    other => return Err(villa::Error::invalid(other.unexpected().to_string())),
                }
            }
            match (manifest, stamp) {
                (Some(dir), None) if !json => Ok(Command::VersionManifest { dir }),
                (Some(_), None) => Err(villa::Error::invalid(
                    "version --manifest DIR takes no --json",
                )),
                (None, Some(src)) if !json => match (out, commit, build_id) {
                    (Some(out), Some(commit), Some(build_id)) => Ok(Command::VersionStamp {
                        src,
                        out,
                        commit,
                        build_id,
                        checkout,
                    }),
                    _ => Err(villa::Error::invalid(
                        "version --stamp SRC needs --out DST, --commit C and --build-id N",
                    )),
                },
                (None, Some(_)) => Err(villa::Error::invalid("version --stamp takes no --json")),
                (Some(_), Some(_)) => Err(villa::Error::invalid(
                    "version takes --manifest DIR or --stamp SRC, not both",
                )),
                (None, None) => Ok(Command::Version { json }),
            }
        }
        "update" => {
            let cwd = std::env::current_dir()
                .map_err(|e| villa::Error::invalid(format!("no working directory: {e}")))?;
            crate::update::parse(&cwd, p.raw_args().map_err(e)?).map(Command::Update)
        }
        "methods" => {
            let mut markdown = None;
            while let Some(arg) = p.next().map_err(e)? {
                match arg {
                    Long("json") if markdown.is_none() => markdown = Some(false),
                    Long("markdown") if markdown.is_none() => markdown = Some(true),
                    other => return Err(villa::Error::invalid(other.unexpected().to_string())),
                }
            }
            let markdown = markdown
                .ok_or_else(|| villa::Error::invalid("methods takes --json or --markdown"))?;
            Ok(Command::Methods { markdown })
        }
        // The helper reads its own arguments (`--spec-fd N -- CMD…`): nothing here may interpret the command's.
        "sandbox-inner" => Ok(Command::SandboxInner {
            args: p.raw_args().map_err(e)?.collect(),
        }),
        // The relay parses its own arguments too (`gleipnir::net::relay::main`).
        "relay" => Ok(Command::Relay {
            args: p.raw_args().map_err(e)?.collect(),
        }),
        // So does the browser host (`browser::host::parse`).
        "browser-host" => Ok(Command::BrowserHost {
            args: p.raw_args().map_err(e)?.collect(),
        }),
        "sandbox" => {
            let sub = match p.next().map_err(e)? {
                Some(Value(v)) => v.string().map_err(e)?,
                Some(other) => return Err(villa::Error::invalid(other.unexpected().to_string())),
                None => return Err(villa::Error::invalid("sandbox needs a subcommand")),
            };
            match sub.as_str() {
                "check" => sandbox_check(&mut p).map(Command::SandboxCheck),
                #[cfg(feature = "test-hooks")]
                "run" => sandbox_run(&mut p).map(Command::SandboxRun),
                // Without the test hooks there is no `sandbox run`: a release build cannot run a spec from a file.
                #[cfg(not(feature = "test-hooks"))]
                "run" => Err(villa::Error::invalid(
                    "sandbox run exists only in a test-hooks build",
                )),
                other => Err(villa::Error::invalid(format!(
                    "unknown sandbox subcommand {other:?}"
                ))),
            }
        }
        "mcp-bridge" => mcp_bridge(&mut p).map(Command::McpBridge),
        "graph" => crate::graph_cli::parse(p.raw_args().map_err(e)?).map(Command::Graph),
        "outside" => crate::outside_cli::parse(p.raw_args().map_err(e)?).map(Command::Outside),
        "change" => {
            crate::workbench_cli::parse("change", p.raw_args().map_err(e)?).map(Command::Workbench)
        }
        "tx" => crate::workbench_cli::parse("tx", p.raw_args().map_err(e)?).map(Command::Workbench),
        "agents" => crate::agents_cli::parse(p.raw_args().map_err(e)?).map(Command::Agents),
        "setups" => crate::setups_cli::parse(p.raw_args().map_err(e)?).map(Command::Setups),
        "settings" => crate::settings_cli::parse(p.raw_args().map_err(e)?).map(Command::Settings),
        "trust" => crate::trust_cli::parse(p.raw_args().map_err(e)?).map(Command::Trust),
        "transcripts" => {
            crate::transcripts_cli::parse(p.raw_args().map_err(e)?).map(Command::Transcripts)
        }
        "servers" => crate::servers_cli::parse(p.raw_args().map_err(e)?).map(Command::Servers),
        group @ ("card" | "message" | "task" | "plan" | "records" | "queue" | "lane" | "flake"
        | "decision" | "memory") => {
            crate::door_cli::parse(group, p.raw_args().map_err(e)?).map(Command::Door)
        }
        "browser" => kanna::parse(p.raw_args().map_err(e)?).map(Command::Browser),
        "job" => crate::job_cli::parse(p.raw_args().map_err(e)?).map(Command::Job),
        "jobs" => crate::jobs_cli::parse(p.raw_args().map_err(e)?).map(Command::Jobs),
        "machines" => crate::machines_cli::parse(p.raw_args().map_err(e)?).map(Command::Machines),
        "runner" => crate::runner_cli::parse(p.raw_args().map_err(e)?).map(Command::Runner),
        "packs" => crate::packs_cli::parse(p.raw_args().map_err(e)?).map(Command::Packs),
        "plugins" => crate::plugins_cli::parse(p.raw_args().map_err(e)?).map(Command::Plugins),
        "services" => crate::services_cli::parse(p.raw_args().map_err(e)?).map(Command::Services),
        "search" => crate::search_cli::parse(p.raw_args().map_err(e)?).map(Command::Search),
        "embed" => crate::embed_serve::parse(p.raw_args().map_err(e)?).map(Command::Embed),
        #[cfg(feature = "test-hooks")]
        "debug-mock" => match p.next().map_err(e)? {
            Some(Value(v)) => Ok(Command::DebugMock { script: v }),
            _ => Err(villa::Error::invalid("debug-mock takes SCRIPT.json")),
        },
        #[cfg(feature = "test-hooks")]
        "debug-lsp-mock" => {
            let words: Vec<OsString> = p.raw_args().map_err(e)?.collect();
            let text = |w: &OsString| w.to_string_lossy().into_owned();
            match words.as_slice() {
                [mode] => Ok(Command::DebugLspMock {
                    mode: text(mode),
                    arg: None,
                }),
                [mode, arg] => Ok(Command::DebugLspMock {
                    mode: text(mode),
                    arg: Some(text(arg)),
                }),
                [mode, port, file] => Ok(Command::DebugLspMock {
                    mode: text(mode),
                    arg: Some(format!("{} {}", text(port), text(file))),
                }),
                _ => Err(villa::Error::invalid(
                    "debug-lsp-mock takes MODE [ARG] or stranger PORT FILE",
                )),
            }
        }
        "embed-worker" => embed_worker(&mut p).map(Command::EmbedWorker),
        "hrafn-parse" => hrafn_parse(&mut p),
        "agy-guard" => crate::agy_guard_cli::parse(p.raw_args().map_err(e)?).map(Command::AgyGuard),
        "private-view" => {
            crate::private_view_cli::parse(p.raw_args().map_err(e)?).map(Command::PrivateView)
        }
        "service" => {
            let name = p.value().map_err(e)?.to_string_lossy().into_owned();
            let dir = PathBuf::from(p.value().map_err(e)?);
            let socket = PathBuf::from(p.value().map_err(e)?);
            let stores = p.value().map_err(e)?.to_string_lossy().parse()?;
            Ok(Command::Service {
                name,
                dir,
                socket,
                stores,
            })
        }
        "recording" => {
            crate::recording_cli::parse(p.raw_args().map_err(e)?).map(Command::Recording)
        }
        "store" => crate::store_cli::parse(p.raw_args().map_err(e)?).map(Command::Store),
        other => Err(villa::Error::invalid(format!("unknown command {other:?}"))),
    }
}

/// `hrafn-parse --lib FILE --grammar NAME --sha256 HASH`: all three, once each.
fn hrafn_parse(p: &mut lexopt::Parser) -> villa::Result<Command> {
    use lexopt::prelude::*;
    let e = |e: lexopt::Error| villa::Error::invalid(e.to_string());
    let (mut lib, mut grammar, mut sha256) = (None, None, None);
    while let Some(arg) = p.next().map_err(e)? {
        match arg {
            Long("lib") => lib = Some(PathBuf::from(p.value().map_err(e)?)),
            Long("grammar") => grammar = Some(p.value().map_err(e)?.string().map_err(e)?),
            Long("sha256") => sha256 = Some(p.value().map_err(e)?.string().map_err(e)?),
            other => return Err(villa::Error::invalid(other.unexpected().to_string())),
        }
    }
    match (lib, grammar, sha256) {
        (Some(lib), Some(grammar), Some(sha256)) => Ok(Command::HrafnParse {
            lib,
            grammar,
            sha256,
        }),
        _ => Err(villa::Error::invalid(
            "hrafn-parse takes --lib FILE --grammar NAME --sha256 HASH",
        )),
    }
}

/// `embed-worker --model ID --dir D --threads N --device auto|cpu --device-cache FILE [--idle-ms N]`, and with
/// test-hooks `--device gpu:NAME`, `--test-park`, `--test-crash-once FILE`, `--test-crash-always`,
/// `--test-rss-cap-mb N`, `--test-power-root DIR`. A repeated option: the last counts.
fn embed_worker(p: &mut lexopt::Parser) -> villa::Result<muninn::search::worker::WorkerArgs> {
    use lexopt::prelude::*;
    use muninn::search::worker::{DeviceArg, WorkerArgs, WorkerTest};
    let e = |e: lexopt::Error| villa::Error::invalid(e.to_string());
    let (mut model, mut dir, mut threads, mut device, mut cache, mut idle_ms) =
        (None, None, None, DeviceArg::Auto, None, None);
    #[allow(unused_mut)] // only the test-hooks switches change it
    let mut test = WorkerTest::default();
    while let Some(arg) = p.next().map_err(e)? {
        match arg {
            Long("model") => model = Some(p.value().map_err(e)?.string().map_err(e)?),
            Long("dir") => dir = Some(PathBuf::from(p.value().map_err(e)?)),
            Long("threads") => {
                let n: usize = p.value().map_err(e)?.parse().map_err(e)?;
                if n == 0 {
                    return Err(villa::Error::invalid("--threads takes a number above 0"));
                }
                threads = Some(n);
            }
            Long("device") => {
                let v = p.value().map_err(e)?.string().map_err(e)?;
                let named = v
                    .strip_prefix("gpu:")
                    .filter(|n| !n.is_empty() && cfg!(feature = "test-hooks"));
                device = match (v.as_str(), named) {
                    ("auto", _) => DeviceArg::Auto,
                    ("cpu", _) => DeviceArg::Cpu,
                    (_, Some(name)) => DeviceArg::Gpu(name.to_string()),
                    (other, None) => {
                        return Err(villa::Error::invalid(format!(
                            "--device takes auto or cpu, not {other:?}"
                        )));
                    }
                }
            }
            Long("device-cache") => cache = Some(PathBuf::from(p.value().map_err(e)?)),
            Long("idle-ms") => {
                let ms: u64 = p.value().map_err(e)?.parse().map_err(e)?;
                if ms == 0 {
                    return Err(villa::Error::invalid("--idle-ms takes a number above 0"));
                }
                idle_ms = Some(ms);
            }
            #[cfg(feature = "test-hooks")]
            Long("test-park") => test.park = true,
            #[cfg(feature = "test-hooks")]
            Long("test-crash-once") => test.crash_once = Some(PathBuf::from(p.value().map_err(e)?)),
            #[cfg(feature = "test-hooks")]
            Long("test-crash-always") => test.crash_always = true,
            #[cfg(feature = "test-hooks")]
            Long("test-rss-cap-mb") => {
                test.rss_cap_mb = Some(p.value().map_err(e)?.parse().map_err(e)?)
            }
            #[cfg(feature = "test-hooks")]
            Long("test-power-root") => test.power_root = Some(PathBuf::from(p.value().map_err(e)?)),
            other => return Err(villa::Error::invalid(other.unexpected().to_string())),
        }
    }
    Ok(WorkerArgs {
        model: model.ok_or_else(|| villa::Error::invalid("embed-worker needs --model ID"))?,
        dir: dir.ok_or_else(|| villa::Error::invalid("embed-worker needs --dir D"))?,
        threads: threads.unwrap_or_else(muninn::search::worker::threads),
        device,
        device_cache: cache
            .ok_or_else(|| villa::Error::invalid("embed-worker needs --device-cache FILE"))?,
        idle_ms,
        test,
    })
}

/// `eval tokens tasks [DIR] | report FILE... | claude --tasks N --model M [--live]`. `--live` is read here and nowhere
/// else: a run that was not typed with it never has `live` set.
fn eval_args(p: &mut lexopt::Parser) -> villa::Result<EvalArgs> {
    use lexopt::prelude::*;
    let e = |e: lexopt::Error| villa::Error::invalid(e.to_string());
    match p.next().map_err(e)? {
        Some(Value(v)) if v == "tokens" => {}
        _ => return Err(villa::Error::invalid("eval takes `tokens`")),
    }
    let part = match p.next().map_err(e)? {
        Some(Value(v)) => v.string().map_err(e)?,
        _ => {
            return Err(villa::Error::invalid(
                "eval tokens takes tasks, report or claude",
            ));
        }
    };
    match part.as_str() {
        "tasks" => {
            let mut dir = None;
            while let Some(arg) = p.next().map_err(e)? {
                match arg {
                    Value(v) if dir.is_none() => dir = Some(PathBuf::from(v)),
                    other => return Err(villa::Error::invalid(other.unexpected().to_string())),
                }
            }
            Ok(EvalArgs::Tasks { dir })
        }
        "report" => {
            let mut files = Vec::new();
            while let Some(arg) = p.next().map_err(e)? {
                match arg {
                    Value(v) => files.push(PathBuf::from(v)),
                    other => return Err(villa::Error::invalid(other.unexpected().to_string())),
                }
            }
            if files.is_empty() {
                return Err(villa::Error::invalid("eval tokens report needs a FILE"));
            }
            Ok(EvalArgs::Report { files })
        }
        "claude" => {
            let (mut tasks, mut model, mut live) = (None, None, false);
            let (mut fallback, mut drgnx, mut repo, mut keys_fd) = (None, None, None, None);
            while let Some(arg) = p.next().map_err(e)? {
                match arg {
                    Long("tasks") => tasks = Some(p.value().map_err(e)?.parse().map_err(e)?),
                    Long("model") => model = Some(p.value().map_err(e)?.string().map_err(e)?),
                    Long("profile-fallback") => {
                        fallback = Some(p.value().map_err(e)?.string().map_err(e)?)
                    }
                    Long("profile-drgnx") => {
                        drgnx = Some(p.value().map_err(e)?.string().map_err(e)?)
                    }
                    Long("repo") => repo = Some(PathBuf::from(p.value().map_err(e)?)),
                    Long("keys-fd") => {
                        keys_fd = Some(
                            p.value()
                                .map_err(e)?
                                .parse::<i32>()
                                .ok()
                                .filter(|n| *n >= 0)
                                .ok_or_else(|| {
                                    villa::Error::invalid("--keys-fd is a descriptor number")
                                })?,
                        )
                    }
                    Long("live") => live = true,
                    other => return Err(villa::Error::invalid(other.unexpected().to_string())),
                }
            }
            let need = |v: Option<String>, what: &str| {
                v.ok_or_else(|| villa::Error::invalid(format!("eval tokens claude needs {what}")))
            };
            Ok(EvalArgs::Claude {
                tasks: tasks
                    .ok_or_else(|| villa::Error::invalid("eval tokens claude needs --tasks N"))?,
                model: need(model, "--model M")?,
                profile_fallback: need(fallback, "--profile-fallback P")?,
                profile_drgnx: need(drgnx, "--profile-drgnx P")?,
                repo,
                keys_fd,
                live,
            })
        }
        other => Err(villa::Error::invalid(format!(
            "eval tokens takes tasks, report or claude, not {other:?}"
        ))),
    }
}

/// `sandbox check [--json] [--tier full|reduced]`, and with test-hooks `[--bwrap PATH]`.
fn sandbox_check(p: &mut lexopt::Parser) -> villa::Result<SandboxCheckArgs> {
    use lexopt::prelude::*;
    let e = |e: lexopt::Error| villa::Error::invalid(e.to_string());
    let mut a = SandboxCheckArgs {
        json: false,
        tier: gleipnir::Tier::Full,
        bwrap: None,
    };
    while let Some(arg) = p.next().map_err(e)? {
        match arg {
            Long("json") => a.json = true,
            Long("tier") => {
                a.tier = match p.value().map_err(e)?.string().map_err(e)?.as_str() {
                    "full" => gleipnir::Tier::Full,
                    "reduced" => gleipnir::Tier::Reduced,
                    other => {
                        return Err(villa::Error::invalid(format!(
                            "--tier takes full or reduced, not {other:?}"
                        )));
                    }
                }
            }
            #[cfg(feature = "test-hooks")]
            Long("bwrap") => a.bwrap = Some(PathBuf::from(p.value().map_err(e)?)),
            other => return Err(villa::Error::invalid(other.unexpected().to_string())),
        }
    }
    Ok(a)
}

/// `sandbox run`'s options, then the command: everything from the first argument that is not an option (after
/// `--`) is the command's, untouched.
#[cfg(feature = "test-hooks")]
fn sandbox_run(p: &mut lexopt::Parser) -> villa::Result<SandboxRunArgs> {
    use lexopt::prelude::*;
    let e = |e: lexopt::Error| villa::Error::invalid(e.to_string());
    let (mut spec, mut result, mut tier) = (None, None, gleipnir::Tier::Full);
    let (mut bwrap, mut pause, mut omit, mut cap) = (None, None, Vec::new(), None);
    let mut settings_guards = false;
    let mut browser_probe = Vec::new();
    let mut command: Vec<OsString> = Vec::new();
    while let Some(arg) = p.next().map_err(e)? {
        match arg {
            Long("spec") => spec = Some(PathBuf::from(p.value().map_err(e)?)),
            Long("result") => result = Some(PathBuf::from(p.value().map_err(e)?)),
            Long("tier") => {
                tier = match p.value().map_err(e)?.string().map_err(e)?.as_str() {
                    "full" => gleipnir::Tier::Full,
                    "reduced" => gleipnir::Tier::Reduced,
                    other => {
                        return Err(villa::Error::invalid(format!(
                            "--tier takes full or reduced, not {other:?}"
                        )));
                    }
                }
            }
            Long("bwrap") => bwrap = Some(PathBuf::from(p.value().map_err(e)?)),
            Long("pause-before-spawn") => pause = Some(PathBuf::from(p.value().map_err(e)?)),
            Long("landlock-omit") => omit.push(PathBuf::from(p.value().map_err(e)?)),
            Long("landlock-abi-cap") => cap = Some(p.value().map_err(e)?.parse().map_err(e)?),
            Long("settings-guards") => settings_guards = true,
            // Taken as it is, even when it starts with `-` (a probe's own flags).
            Long("browser-probe") => browser_probe.push(p.value().map_err(e)?.string().map_err(e)?),
            Value(first) => {
                command.push(first);
                command.extend(p.raw_args().map_err(e)?);
                break;
            }
            other => return Err(villa::Error::invalid(other.unexpected().to_string())),
        }
    }
    let command = command
        .into_iter()
        .map(|a| {
            a.into_string()
                .map_err(|a| villa::Error::invalid(format!("the command is not UTF-8: {a:?}")))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(SandboxRunArgs {
        spec: spec.ok_or_else(|| villa::Error::invalid("sandbox run needs --spec FILE"))?,
        result: result.ok_or_else(|| villa::Error::invalid("sandbox run needs --result FILE"))?,
        tier,
        bwrap,
        pause_before_spawn: pause,
        landlock_omit: omit,
        landlock_abi_cap: cap,
        settings_guards,
        browser_probe,
        command: (!command.is_empty())
            .then_some(command)
            .ok_or_else(|| villa::Error::invalid("sandbox run needs a command after --"))?,
    })
}

/// `mcp-bridge --socket PATH`, or `mcp-bridge --outside --kind KIND [--cwd DIR] [--tier core|process|full]`; with
/// test-hooks also `[--bridge-backoff-ms N] [--bridge-give-up-ms N]`.
fn mcp_bridge(p: &mut lexopt::Parser) -> villa::Result<BridgeArgs> {
    use lexopt::prelude::*;
    let e = |e: lexopt::Error| villa::Error::invalid(e.to_string());
    let (mut socket, mut outside, mut kind, mut cwd, mut tier) = (None, false, None, None, None);
    #[cfg_attr(not(feature = "test-hooks"), allow(unused_mut))]
    let (mut backoff_ms, mut give_up_ms) = (None, None);
    while let Some(arg) = p.next().map_err(e)? {
        match arg {
            Long("socket") => socket = Some(PathBuf::from(p.value().map_err(e)?)),
            Long("outside") => outside = true,
            Long("kind") => kind = Some(p.value().map_err(e)?.string().map_err(e)?),
            Long("cwd") => cwd = Some(PathBuf::from(p.value().map_err(e)?)),
            Long("tier") => {
                let word = p.value().map_err(e)?.string().map_err(e)?;
                tier = Some(
                    serde_json::from_value(serde_json::json!(word)).map_err(|_| {
                        villa::Error::invalid(format!(
                            "--tier takes core, process or full, not {word:?}"
                        ))
                    })?,
                );
            }
            #[cfg(feature = "test-hooks")]
            Long("bridge-backoff-ms") => backoff_ms = Some(millis_above_0(p, "bridge-backoff-ms")?),
            #[cfg(feature = "test-hooks")]
            Long("bridge-give-up-ms") => give_up_ms = Some(millis_above_0(p, "bridge-give-up-ms")?),
            other => return Err(villa::Error::invalid(other.unexpected().to_string())),
        }
    }
    let target = match (socket, outside) {
        (Some(_), true) => {
            return Err(villa::Error::invalid(
                "mcp-bridge takes --socket PATH or --outside, not both",
            ));
        }
        (None, false) => {
            return Err(villa::Error::invalid(
                "mcp-bridge needs --socket PATH or --outside --kind KIND",
            ));
        }
        (Some(_), false) if kind.is_some() || cwd.is_some() || tier.is_some() => {
            return Err(villa::Error::invalid(
                "--kind, --cwd and --tier go with --outside",
            ));
        }
        (Some(s), false) if !s.is_absolute() => {
            return Err(villa::Error::invalid(format!(
                "--socket takes an absolute path, not {}",
                s.display()
            )));
        }
        (Some(s), false) => BridgeTarget::Socket(s),
        (None, true) => {
            let kind = kind
                .ok_or_else(|| villa::Error::invalid("mcp-bridge --outside needs --kind KIND"))?;
            if serde_json::from_value::<runstav::types::AgentKind>(serde_json::json!(kind)).is_err()
            {
                return Err(villa::Error::invalid(format!(
                    "--kind takes lowercase letters, digits, _ and - (a letter or digit first, at most 32), not {kind:?}"
                )));
            }
            if let Some(c) = &cwd
                && !abs_path(c)
            {
                return Err(villa::Error::invalid(format!(
                    "--cwd takes an absolute local path, not {}",
                    c.display()
                )));
            }
            BridgeTarget::Outside { kind, cwd, tier }
        }
    };
    Ok(BridgeArgs {
        target,
        backoff_ms,
        give_up_ms,
    })
}

/// Is P an absolute local path the hub takes (`runstav::types::AbsPath`)?
pub fn abs_path(p: &std::path::Path) -> bool {
    p.to_str().is_some_and(|s| {
        serde_json::from_value::<runstav::types::AbsPath>(serde_json::json!(s)).is_ok()
    })
}

#[cfg(feature = "test-hooks")]
fn millis_above_0(p: &mut lexopt::Parser, name: &str) -> villa::Result<u64> {
    use lexopt::prelude::*;
    let e = |e: lexopt::Error| villa::Error::invalid(e.to_string());
    let ms: u64 = p.value().map_err(e)?.parse().map_err(e)?;
    if ms == 0 {
        return Err(villa::Error::invalid(format!(
            "--{name} takes a number above 0"
        )));
    }
    Ok(ms)
}

/// `SID[:JOB]`, each a name of letters, digits, `-` and `_` (it becomes part of a socket's file name).
#[cfg(feature = "test-hooks")]
fn agent_socket(v: &str) -> villa::Result<AgentSocket> {
    let name_ok = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    };
    let (sid, job) = match v.split_once(':') {
        Some((s, j)) => (s, Some(j)),
        None => (v, None),
    };
    if !name_ok(sid) || job.is_some_and(|j| !name_ok(j)) {
        return Err(villa::Error::invalid(format!(
            "--agent-socket takes SID[:JOB] (letters, digits, - and _), not {v:?}"
        )));
    }
    Ok(AgentSocket {
        sid: sid.to_string(),
        job: job.map(str::to_string),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(args: &[&str]) -> villa::Result<Command> {
        parse(args.iter().map(OsString::from))
    }

    #[test]
    fn serve_and_version_parse() {
        assert_eq!(p(&["serve"]), Ok(Command::Serve(ServeArgs::default())));
        assert_eq!(
            p(&["serve", "--foreground", "--parent-pid", "42"]),
            Ok(Command::Serve(ServeArgs {
                foreground: true,
                parent_pid: Some(42),
                ..ServeArgs::default()
            }))
        );
        // the last --parent-pid counts (a test can name its own parent after the harness's)
        assert_eq!(
            p(&["serve", "--parent-pid", "42", "--parent-pid", "43"]),
            Ok(Command::Serve(ServeArgs {
                parent_pid: Some(43),
                ..ServeArgs::default()
            }))
        );
        assert_eq!(
            p(&["serve", "--supervisor", "launchd"]),
            Ok(Command::Serve(ServeArgs {
                supervisor: Supervisor::Launchd,
                ..ServeArgs::default()
            }))
        );
        assert_eq!(
            p(&["serve", "--supervisor", "self"]),
            Ok(Command::Serve(ServeArgs {
                supervisor: Supervisor::SelfDetached,
                ..ServeArgs::default()
            }))
        );
        assert_eq!(
            p(&["ensure"]),
            Ok(Command::Ensure {
                timeout: ENSURE_TIMEOUT
            })
        );
        assert_eq!(
            p(&["ensure", "--timeout", "9"]),
            Ok(Command::Ensure {
                timeout: Duration::from_secs(9)
            })
        );
        assert_eq!(
            p(&["stop"]),
            Ok(Command::Stop {
                timeout: STOP_TIMEOUT
            })
        );
        assert_eq!(p(&["status"]), Ok(Command::Status { json: false }));
        assert_eq!(p(&["status", "--json"]), Ok(Command::Status { json: true }));
        assert_eq!(p(&["doctor", "--json"]), Ok(Command::Doctor { json: true }));
        assert_eq!(p(&["doctor"]), Ok(Command::Doctor { json: false }));
        assert_eq!(p(&["restart"]), Ok(Command::Restart));
        // `--live` is set only when typed
        let claude = |live: bool| {
            Ok(Command::Eval(EvalArgs::Claude {
                tasks: 3,
                model: "m".into(),
                profile_fallback: "a".into(),
                profile_drgnx: "b".into(),
                repo: None,
                keys_fd: None,
                live,
            }))
        };
        let base = [
            "eval",
            "tokens",
            "claude",
            "--tasks",
            "3",
            "--model",
            "m",
            "--profile-fallback",
            "a",
            "--profile-drgnx",
            "b",
        ];
        assert_eq!(p(&base), claude(false));
        let mut live = base.to_vec();
        live.push("--live");
        assert_eq!(p(&live), claude(true));
        assert!(
            p(&["eval", "tokens", "claude", "--tasks", "3", "--model", "m"]).is_err(),
            "both profiles are needed"
        );
        assert_eq!(
            p(&["eval", "tokens", "tasks"]),
            Ok(Command::Eval(EvalArgs::Tasks { dir: None }))
        );
        assert!(
            p(&["eval", "tokens", "report"]).is_err(),
            "a report needs a file"
        );
        assert!(p(&["eval", "other"]).is_err());
        assert_eq!(p(&["debug", "stacks"]), Ok(Command::DebugStacks));
        assert!(p(&["debug"]).is_err());
        assert!(p(&["debug", "stacks", "now"]).is_err());
        assert_eq!(
            p(&["debug", "memory"]),
            Ok(Command::DebugMemory { json: false })
        );
        assert_eq!(
            p(&["debug", "memory", "--json"]),
            Ok(Command::DebugMemory { json: true })
        );
        assert!(p(&["debug", "memory", "now"]).is_err());
        assert_eq!(p(&["version"]), Ok(Command::Version { json: false }));
        assert_eq!(
            p(&[
                "version",
                "--stamp",
                "a",
                "--out",
                "b",
                "--commit",
                "c0ffee",
                "--build-id",
                "7"
            ]),
            Ok(Command::VersionStamp {
                src: "a".into(),
                out: "b".into(),
                commit: "c0ffee".into(),
                build_id: "7".into(),
                checkout: String::new(),
            })
        );
        assert!(p(&["version", "--stamp", "a", "--out", "b", "--commit", "c"]).is_err());
        assert!(p(&["version", "--stamp", "a", "--manifest", "d"]).is_err());
        assert_eq!(
            p(&["version", "--json"]),
            Ok(Command::Version { json: true })
        );
        assert_eq!(
            p(&["methods", "--json"]),
            Ok(Command::Methods { markdown: false })
        );
        assert_eq!(
            p(&["methods", "--markdown"]),
            Ok(Command::Methods { markdown: true })
        );
    }

    /// `sandbox-inner` takes its arguments raw: nothing after it is read as an option of ratatoskr's, so a
    /// command's own flags reach the helper unchanged, and no runtime is involved in parsing it.
    #[test]
    fn sandbox_inner_parses_without_a_runtime() {
        let rest = [
            "--spec-fd",
            "3",
            "--",
            "/bin/sh",
            "-c",
            "echo --json",
            "--nope",
        ];
        let mut all = vec!["sandbox-inner"];
        all.extend(rest);
        assert_eq!(
            p(&all),
            Ok(Command::SandboxInner {
                args: rest.map(OsString::from).to_vec()
            })
        );
        assert_eq!(
            p(&["sandbox-inner"]),
            Ok(Command::SandboxInner { args: vec![] })
        );
    }

    /// `relay` takes its arguments raw, like `sandbox-inner`: the relay parses its own.
    #[test]
    fn relay_parses_raw() {
        let rest = [
            "--ready-fd",
            "3",
            "3128=/run/drgnx/proxy.sock",
            "--parent-pid",
            "7",
        ];
        let mut all = vec!["relay"];
        all.extend(rest);
        assert_eq!(
            p(&all),
            Ok(Command::Relay {
                args: rest.map(OsString::from).to_vec()
            })
        );
    }

    /// `browser-host` takes its arguments raw too: the host parses its own.
    #[test]
    fn browser_host_parses_raw() {
        let rest = ["--hub-fd", "3", "--ready-fd", "4", "--full", "--json"];
        let mut all = vec!["browser-host"];
        all.extend(rest);
        assert_eq!(
            p(&all),
            Ok(Command::BrowserHost {
                args: rest.map(OsString::from).to_vec()
            })
        );
    }

    #[test]
    fn sandbox_check_parses() {
        let args = |json, tier| {
            Ok(Command::SandboxCheck(SandboxCheckArgs {
                json,
                tier,
                bwrap: None,
            }))
        };
        assert_eq!(p(&["sandbox", "check"]), args(false, gleipnir::Tier::Full));
        assert_eq!(
            p(&["sandbox", "check", "--json", "--tier", "reduced"]),
            args(true, gleipnir::Tier::Reduced)
        );
        assert_eq!(
            p(&["sandbox", "check", "--tier", "full"]),
            args(false, gleipnir::Tier::Full)
        );
        for bad in [
            &["sandbox", "check", "--tier", "half"][..],
            &["sandbox", "check", "--tier"],
            &["sandbox", "check", "extra"],
            &["sandbox", "check", "--yaml"],
        ] {
            assert!(p(bad).is_err(), "{bad:?} parsed");
        }
    }

    /// `--bwrap` is a test hook: a release build refuses it, a test build takes it.
    #[test]
    fn bwrap_override_needs_test_hooks() {
        let r = p(&["sandbox", "check", "--bwrap", "/opt/bwrap"]);
        #[cfg(feature = "test-hooks")]
        assert_eq!(
            r,
            Ok(Command::SandboxCheck(SandboxCheckArgs {
                json: false,
                tier: gleipnir::Tier::Full,
                bwrap: Some("/opt/bwrap".into()),
            }))
        );
        #[cfg(not(feature = "test-hooks"))]
        assert!(r.unwrap_err().message().contains("--bwrap"));
    }

    /// A release build has no `sandbox run`: a spec from a file never runs there.
    #[cfg(not(feature = "test-hooks"))]
    #[test]
    fn sandbox_run_refused_without_test_hooks() {
        let r = p(&[
            "sandbox",
            "run",
            "--spec",
            "/s",
            "--result",
            "/r",
            "--",
            "/bin/true",
        ]);
        assert!(r.unwrap_err().message().contains("test-hooks"));
    }

    #[cfg(feature = "test-hooks")]
    #[test]
    fn sandbox_run_parses() {
        assert_eq!(
            p(&[
                "sandbox",
                "run",
                "--spec",
                "/s.json",
                "--result",
                "/r.json",
                "--tier",
                "reduced",
                "--bwrap",
                "/b",
                "--pause-before-spawn",
                "/f",
                "--landlock-omit",
                "/a",
                "--landlock-omit",
                "/b",
                "--landlock-abi-cap",
                "8",
                "--settings-guards",
                "--browser-probe",
                "/p",
                "--browser-probe",
                "--as-browser",
                "--",
                "/bin/sh",
                "-c",
                "echo --spec",
            ]),
            Ok(Command::SandboxRun(SandboxRunArgs {
                spec: "/s.json".into(),
                result: "/r.json".into(),
                tier: gleipnir::Tier::Reduced,
                bwrap: Some("/b".into()),
                pause_before_spawn: Some("/f".into()),
                landlock_omit: vec!["/a".into(), "/b".into()],
                landlock_abi_cap: Some(8),
                settings_guards: true,
                browser_probe: vec!["/p".into(), "--as-browser".into()],
                command: vec!["/bin/sh".into(), "-c".into(), "echo --spec".into()],
            }))
        );
        let Ok(Command::SandboxRun(a)) =
            p(&["sandbox", "run", "--spec", "s", "--result", "r", "--", "x"])
        else {
            panic!("parses");
        };
        assert_eq!(a.tier, gleipnir::Tier::Full, "the default tier");
        assert!(!a.settings_guards, "no guards unless asked");
        for bad in [
            &["sandbox", "run", "--result", "r", "--", "x"][..],
            &["sandbox", "run", "--spec", "s", "--", "x"],
            &["sandbox", "run", "--spec", "s", "--result", "r"],
            &[
                "sandbox", "run", "--spec", "s", "--result", "r", "--tier", "half", "--", "x",
            ],
            &[
                "sandbox",
                "run",
                "--spec",
                "s",
                "--result",
                "r",
                "--landlock-abi-cap",
                "x",
                "--",
                "x",
            ],
        ] {
            assert!(p(bad).is_err(), "{bad:?} parsed");
        }
    }

    #[test]
    fn usage_errors() {
        for bad in [
            &[][..],
            &["frobnicate"],
            &["serve", "--nope"],
            &["serve", "--parent-pid"],
            &["serve", "--parent-pid", "x"],
            &["serve", "--parent-pid", "0"],
            &["serve", "extra"],
            &["serve", "--supervisor"],
            &["serve", "--supervisor", "systemd"],
            &["ensure", "--timeout"],
            &["ensure", "--timeout", "x"],
            &["stop", "extra"],
            &["status", "--yaml"],
            &["restart", "now"],
            &["version", "--yaml"],
            &["methods"],
            &["methods", "--json", "--markdown"],
            &["methods", "--yaml"],
            &["sandbox"],
            &["sandbox", "frobnicate"],
        ] {
            assert!(p(bad).is_err(), "{bad:?} parsed");
        }
    }

    // [D] the usage is what a caller reads with no arguments or a wrong word: the runners' `jobs` lines are in it (the
    // callers call `ratatoskr jobs` directly), and the runner's `feature` door
    #[test]
    fn the_usage_lists_the_jobs_lines() {
        for line in [
            "drgnx jobs [--once]",
            "drgnx jobs check WORKTREE",
            "drgnx jobs green WORKTREE|COMMIT",
            "drgnx jobs why J",
            "drgnx jobs project add PATH",
            "drgnx jobs allow PROJECT CLASS",
            "feature NAME F on|off --project P",
        ] {
            assert!(USAGE.contains(line), "the usage lacks {line:?}");
        }
    }

    #[test]
    fn mcp_bridge_parses() {
        let bridge = |target| {
            Ok(Command::McpBridge(BridgeArgs {
                target,
                backoff_ms: None,
                give_up_ms: None,
            }))
        };
        assert_eq!(
            p(&["mcp-bridge", "--socket", "/run/s/abc/mcp.sock"]),
            bridge(BridgeTarget::Socket("/run/s/abc/mcp.sock".into()))
        );
        assert_eq!(
            p(&["mcp-bridge", "--outside", "--kind", "codex"]),
            bridge(BridgeTarget::Outside {
                kind: "codex".into(),
                cwd: None,
                tier: None
            })
        );
        use runstav::methods::mcp::ToolTier;
        for (word, want) in [
            ("core", ToolTier::Core),
            ("process", ToolTier::Process),
            ("full", ToolTier::Full),
        ] {
            assert_eq!(
                p(&["mcp-bridge", "--outside", "--kind", "codex", "--tier", word]),
                bridge(BridgeTarget::Outside {
                    kind: "codex".into(),
                    cwd: None,
                    tier: Some(want)
                })
            );
        }
        assert!(
            p(&[
                "mcp-bridge",
                "--outside",
                "--kind",
                "codex",
                "--tier",
                "all"
            ])
            .is_err()
        );
        assert!(p(&["mcp-bridge", "--socket", "/s", "--tier", "core"]).is_err());
        assert_eq!(
            p(&[
                "mcp-bridge",
                "--kind",
                "gry-worker_2",
                "--outside",
                "--cwd",
                "/w/x"
            ]),
            bridge(BridgeTarget::Outside {
                kind: "gry-worker_2".into(),
                cwd: Some("/w/x".into()),
                tier: None
            })
        );
        for bad in [
            &["mcp-bridge"][..],
            &["mcp-bridge", "--socket"],
            &["mcp-bridge", "--socket", "rel/mcp.sock"],
            &[
                "mcp-bridge",
                "--socket",
                "/s",
                "--outside",
                "--kind",
                "codex",
            ],
            &["mcp-bridge", "--socket", "/s", "--kind", "codex"],
            &["mcp-bridge", "--socket", "/s", "--cwd", "/w"],
            &["mcp-bridge", "--outside"],
            &["mcp-bridge", "--outside", "--kind", "Claude"],
            &["mcp-bridge", "--outside", "--kind", "-x"],
            &["mcp-bridge", "--outside", "--kind", "codex", "--cwd", "rel"],
            &[
                "mcp-bridge",
                "--outside",
                "--kind",
                "codex",
                "--cwd",
                "/ssh:h:/x",
            ],
            &["mcp-bridge", "--outside", "--kind", "codex", "extra"],
        ] {
            assert!(p(bad).is_err(), "{bad:?} parsed");
        }
    }

    /// The redial's timings are test hooks: a release build refuses them.
    #[test]
    fn bridge_timings_need_test_hooks() {
        let r = p(&[
            "mcp-bridge",
            "--socket",
            "/s",
            "--bridge-backoff-ms",
            "10",
            "--bridge-give-up-ms",
            "200",
        ]);
        #[cfg(feature = "test-hooks")]
        {
            assert_eq!(
                r,
                Ok(Command::McpBridge(BridgeArgs {
                    target: BridgeTarget::Socket("/s".into()),
                    backoff_ms: Some(10),
                    give_up_ms: Some(200),
                }))
            );
            assert!(p(&["mcp-bridge", "--socket", "/s", "--bridge-backoff-ms", "0"]).is_err());
        }
        #[cfg(not(feature = "test-hooks"))]
        assert!(r.is_err());
    }

    #[cfg(not(feature = "test-hooks"))]
    #[test]
    fn agent_socket_is_unknown_without_test_hooks() {
        assert!(p(&["serve", "--foreground", "--agent-socket", "s1"]).is_err());
        assert!(p(&["serve", "--gateway-port", "4100"]).is_err());
        assert!(p(&["serve", "--test-ignore-shutdown"]).is_err());
        assert!(p(&["serve", "--test-clock"]).is_err());
        assert!(p(&["serve", "--test-sequencer"]).is_err());
        assert!(p(&["serve", "--test-hold-store"]).is_err());
        assert!(p(&["serve", "--test-hold-stop"]).is_err());
        assert!(p(&["serve", "--test-control-panic"]).is_err());
    }

    #[cfg(feature = "test-hooks")]
    #[test]
    fn agent_socket_needs_foreground_and_a_safe_name() {
        assert_eq!(
            p(&[
                "serve",
                "--foreground",
                "--agent-socket",
                "s1:j1",
                "--agent-socket",
                "s2"
            ]),
            Ok(Command::Serve(ServeArgs {
                foreground: true,
                agent_sockets: vec![
                    AgentSocket {
                        sid: "s1".into(),
                        job: Some("j1".into())
                    },
                    AgentSocket {
                        sid: "s2".into(),
                        job: None
                    },
                ],
                ..ServeArgs::default()
            }))
        );
        assert_eq!(
            p(&["serve", "--embed-idle-ms", "1000"]),
            Ok(Command::Serve(ServeArgs {
                embed_idle_ms: Some(1000),
                ..ServeArgs::default()
            }))
        );
        assert!(p(&["serve", "--embed-idle-ms", "0"]).is_err());
        assert_eq!(
            p(&["serve", "--gateway-port", "4100", "--test-ignore-shutdown"]),
            Ok(Command::Serve(ServeArgs {
                gateway_port: Some(4100),
                ignore_shutdown: true,
                ..ServeArgs::default()
            }))
        );
        assert!(p(&["serve", "--gateway-port", "0"]).is_err());
        assert_eq!(
            p(&["serve", "--test-clock"]),
            Ok(Command::Serve(ServeArgs {
                test_clock: true,
                ..ServeArgs::default()
            }))
        );
        assert_eq!(
            p(&["serve", "--test-sequencer"]),
            Ok(Command::Serve(ServeArgs {
                test_clock: true,
                test_sequencer: true,
                ..ServeArgs::default()
            })),
            "the sequencer runs on the virtual clock"
        );
        assert_eq!(
            p(&["serve", "--test-hold-store"]),
            Ok(Command::Serve(ServeArgs {
                test_hold_store: true,
                ..ServeArgs::default()
            }))
        );
        assert_eq!(
            p(&["serve", "--test-hold-stop"]),
            Ok(Command::Serve(ServeArgs {
                test_hold_stop: true,
                ..ServeArgs::default()
            }))
        );
        assert!(
            p(&["serve", "--agent-socket", "s1"]).is_err(),
            "without --foreground"
        );
        for bad in ["", "../x", "a/b", "s1:", ":j", "s 1"] {
            assert!(
                p(&["serve", "--foreground", "--agent-socket", bad]).is_err(),
                "{bad:?}"
            );
        }
    }
}
