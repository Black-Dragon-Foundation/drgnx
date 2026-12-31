//! Hattr, the settings the hub reads itself (design §11.1; docs/develop/hub.md, "Settings"): `<config>/settings.toml`,
//! `<config>/machine.toml`, a project's `.drgnx/settings.toml` and its project-local file, read through `skipan`, and
//! the shipped `settings/defaults.toml` as the `built-in` level.  The hub reaches it as `ratatoskr::settings`.  It sits
//! on `vitni` (the last good values and the overrides are kept in `runtime.db`'s `kv`), `eykt` and `stofn`.
//!
//! Only the runtime settings ([`RUNTIME`]) are defined; every other key of a file (the editor's, a package's) is
//! skipped, so it never stops the hub.  One decoder serves the files and the overrides alike (`overrides::from_json`,
//! on JSON).  A file that does not read gives the `strict` settings (the agents') their shipped defaults and the
//! others their last good values (kept in `runtime.db`'s `kv`); an entry with a mistake falls back alone, by its own
//! rule.  Each problem is a `notice`.
//!
//! - [`load`]: the file checks, the stack of levels and the fallbacks ([`Settings::load`]).
//! - [`profiles`]: the agents' settings (`AgentProfile`, routes, OpenRouter restrictions).
//! - [`providers`]: the AI settings (provider entries, role chains) and the provider table (`ProviderConfig`).
//! - [`reads`]: the settings by name, for a part of the hub that can run in a service.
//! - [`overrides`]: the settings an agent or the user sets for a scope, kept in `runtime.db`.
//! - [`writing`]: which files a program is writing in place now, so that no half of one is read.
//!
//! The editor as the agents' settings tools reach it (`settings/proposed`, `settings/explain`) is the hub's
//! (`ratatoskr::settings::agents`).

pub mod containers;
pub mod disk;
mod facts;
pub mod host;
pub mod load;
pub mod matrix;
mod narrow;
pub mod overrides;
pub mod profiles;
pub mod providers;
pub mod reads;
pub mod retention;
pub mod servers;
mod store;
pub mod styles;
pub mod trust;
pub mod writing;

#[cfg(test)]
mod projects;
#[cfg(test)]
mod styles_tests;
#[cfg(test)]
mod tests;

use std::sync::OnceLock;

use serde_json::{Value, json};
use skipan::{Merge, Narrow};

pub use load::{FileState, Kv, Loaded, Problem};
pub use profiles::{AgentProfile, AgentRoute, OpenRouterRestrictions};
pub use providers::{ChainStep, ProviderEntry, RoleChain};
pub use skipan::inside;
pub use store::{
    BUS_STORE, Confirmed, Current, Explained, LayerValue, Outcome, PENDING_WAIT, Pending, Settings,
    View,
};

/// The shipped defaults, embedded at build time: with no file the hub has every preset and built-in profile.
pub const DEFAULTS: &str = include_str!("../../../../settings/defaults.toml");

/// What a runtime setting falls back to when its value cannot be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnError {
    /// The shipped default (`strict`): never a half-read value.
    Strict,
    /// The last good value, kept in `runtime.db`'s `kv`; else the default.
    LastGood,
}

/// A runtime setting: its key, its fallback and what it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RuntimeSetting {
    /// `<area>.<rest>`: the key in a settings file (`agents.profiles`).
    pub name: &'static str,
    pub on_error: OnError,
    /// How the values of the levels combine.
    pub merge: Merge,
    pub doc: &'static str,
}

const fn setting(name: &'static str, on_error: OnError, doc: &'static str) -> RuntimeSetting {
    RuntimeSetting {
        name,
        on_error,
        merge: Merge::Replace,
        doc,
    }
}

impl RuntimeSetting {
    /// The setting, whose value in a repository's file joins the user's by BY ([`narrow`]).
    const fn narrowed(self, by: Narrow) -> RuntimeSetting {
        RuntimeSetting {
            merge: Merge::Narrow(by),
            ..self
        }
    }
}

const S: OnError = OnError::Strict;
const L: OnError = OnError::LastGood;

/// The runtime settings (the agents' and the AI providers' settings, and `agents.allow-unsandboxed`).
pub const RUNTIME: &[RuntimeSetting] = &[
    setting(
        "agents.profiles",
        S,
        "The user's agent profiles, a table name to profile.",
    ),
    setting(
        "agents.default",
        S,
        "The profile an agent starts on when none is named.",
    ),
    setting(
        "agents.mcp",
        S,
        "The MCP servers an agent session gets (coordination, search).",
    ),
    setting(
        "agents.routes",
        S,
        "Which profiles do a job role: a table role to profile names.",
    ),
    setting(
        "agents.openrouter",
        S,
        "Which providers OpenRouter may use for the agents' requests.",
    ),
    setting(
        "agents.allow-unsandboxed",
        S,
        "Whether an agent may run with no sandbox.",
    ),
    setting(
        "agents.start-env-names",
        S,
        "The names an editor module may add to a session's environment.",
    ),
    setting(
        "agents.trace-opens",
        S,
        "The providers whose shell steps' opens are traced on Linux.",
    ),
    setting(
        "agents.history",
        S,
        "Whether the other CLIs' past sessions are read and indexed.",
    ),
    setting(
        "agents.history-days",
        S,
        "How many days of past sessions are read.",
    ),
    setting(
        "agents.history-providers",
        S,
        "The CLIs whose past sessions are read.",
    ),
    setting(
        "ai.providers",
        L,
        "The user's AI providers, each replacing the preset of its id.",
    ),
    setting("ai.roles", L, "The user's role chains."),
    setting(
        "agents.matrix",
        S,
        "The agents' permission matrix: base preset, time presets and cells.",
    ),
    setting(
        "agents.away-after",
        S,
        "Seconds without the user before the matrix's away presets apply.",
    ),
    setting(
        "agents.wait-refusals",
        S,
        "How many refusals an agent waits out.",
    ),
    setting(
        "agents.close-idle-after",
        S,
        "Seconds after which an idle session closes.",
    ),
    setting(
        "agents.after-exit",
        S,
        "What a session does when its agent exits on its own: wait, end or relaunch.",
    ),
    setting(
        "agents.relaunch-limit",
        S,
        "How many relaunches after-exit relaunch makes in ten minutes.",
    ),
    setting(
        "agents.programs",
        S,
        "What the hub does with an act that only you do when a program of an agent asks for it and the editor has a place for it: count or refuse.",
    ),
    setting(
        "agents.outside-manager",
        S,
        "Whether an outside agent bound as a manager starts and steers hub-run workers with the manager tools; off: those tools refuse it.",
    ),
    setting(
        "agents.clear-trigger",
        S,
        "The input size, in tokens, from which the gateway clears old tool results of a hub-run agent.",
    ),
    setting(
        "agents.clear-keep",
        S,
        "How many of the newest tool uses of a hub-run agent keep their results when old ones are cleared.",
    ),
    setting(
        "agents.clear-at-least",
        S,
        "The least number of tokens an Anthropic clear of old tool results must free to be worth it.",
    ),
    setting(
        "agents.ended-days",
        S,
        "Days an ended session stays in the list of agents; its saved conversation stays until you delete it.",
    ),
    setting(
        "agents.checkpoint-cap",
        S,
        "The bytes of checkpoints a session keeps.",
    ),
    setting("agents.job-memory", S, "The memory cap of a container job."),
    setting(
        "agents.net-hosts",
        S,
        "The hosts a granted network reaches, per tier name.",
    ),
    setting(
        "agents.container-images",
        S,
        "The images a container job may run, by name, pinned by digest.",
    ),
    setting(
        "agents.silent-after",
        S,
        "Seconds without an update per kind of work.",
    ),
    setting(
        "agents.repeat-limit",
        S,
        "How often an agent may repeat a step.",
    ),
    setting(
        "agents.no-progress-tokens",
        S,
        "Tokens without progress before the agent is stopped.",
    ),
    setting(
        "agents.manager-context",
        S,
        "The share of a manager's context at which it hands over.",
    ),
    setting(
        "agents.model-prices",
        S,
        "What a model costs, by model-id prefix or provider name.",
    ),
    setting(
        "agents.browser-program",
        S,
        "The browser an agent session gets (an absolute path).",
    ),
    setting(
        "agents.browser-local-ports",
        S,
        "The loopback ports a session with the browser may reach.",
    ),
    setting(
        "agents.browser-deny-hosts",
        S,
        "The hosts the browser may not reach.",
    ),
    setting(
        "agents.browser-max-message",
        S,
        "The largest message of the browser's channel, in bytes.",
    ),
    setting(
        "agents.browser-idle",
        S,
        "Seconds after which an idle browser stops.",
    ),
    setting(
        "agents.browser-once-window",
        S,
        "Seconds a once-approval holds.",
    ),
    setting(
        "agents.session-memory",
        S,
        "The memory cap of a session with its browser.",
    ),
    setting(
        "agents.browser-memory-high",
        S,
        "The percent of the session's cap at which the browser is stopped.",
    ),
    setting(
        "runners.send",
        S,
        "Which of a project's jobs may leave this machine: all, heavy or none.",
    ),
    setting(
        "runners.heavy",
        S,
        "The suite or command patterns whose jobs are heavy.",
    ),
    setting(
        "runners.image",
        S,
        "The image a runner runs a project's command jobs in, by digest.",
    ),
    setting(
        "runners.weight",
        S,
        "A project's weight in the queue's fairness.",
    ),
    setting(
        "runners.project-visibility",
        S,
        "public or private: what makes a job public.",
    ),
    setting(
        "runners.shared-overlay",
        S,
        "Whether a shared runner may get uncommitted files.",
    ),
    setting("runners.job-keys", S, "The keys a project's jobs may name."),
    setting(
        "runners.mac-tools",
        S,
        "The Homebrew packages a project's Mac jobs need.",
    ),
    setting(
        "runners.mac-toolchains",
        S,
        "The toolchains a project's Mac jobs need, as mise pins.",
    ),
    setting(
        "runners.origin-key",
        S,
        "The name of a project's deploy key for its private origin.",
    ),
    setting(
        "runners.jobs-overlay",
        S,
        "A project's pack overlay folder with its own jobs.toml.",
    ),
    setting(
        "jobs.wait-limit",
        S,
        "How long a job may wait, in seconds, for what may never come (a machine, a gap, a priority ahead); a wait behind other jobs has none.",
    ),
    setting(
        "jobs.quiet-minutes",
        S,
        "How many minutes a running job may show no life (no CPU, no output, no test progress) before it is called quiet.",
    ),
    setting(
        "jobs.manifests-per-key",
        S,
        "How many manifests of recorded reads the job store keeps for one unit and one fixed part of its key (at least 1).",
    ),
    setting(
        "jobs.checks-shown",
        S,
        "How many ended checks `jobs checks` and the jobs panel list besides the open ones (1 to 200).",
    ),
    setting(
        "jobs.sizing",
        S,
        "How the runners size a job: the memory margin, the cold window, the `oom` re-run, the probes and the ladder's triggers, as one table (per machine under `machine.NAME`).",
    ),
    setting(
        "recordings.root",
        S,
        "The folder of recorded runs the disk register counts.",
    ),
    setting(
        "records.adopt",
        S,
        "Whether a folder's record files are adopted (off after `records/forget-root`; a team may set it in the repository).",
    ),
    setting(
        "store.group-limit",
        S,
        "At most this many writes in one commit of a hub store (1 to 4096): the first write and the writes queued behind it.",
    ),
    setting(
        "store.work-db-group-limit",
        S,
        "At most this many writes in one commit of work.db (1 to 4096).",
    ),
    setting(
        "work.only-user-closes",
        S,
        "Whether only the user closes tasks: an agent's `done` is proposed to the user (per project in the project-local file).",
    ),
    setting(
        "work.loop-records-need-manager",
        S,
        "Whether only the manager writes the loop's records (`dispatch`, `ruling_add`); off: any bound agent that is not a chat.",
    ),
    setting(
        "work.integration-branches",
        L,
        "The branches a merge of the queue lands in (the ref watcher, a ledger's merged branch; per project).",
    ),
    setting(
        "work.flake-proof-runs",
        S,
        "How many green runs of a flake's test after its fix prove it fixed (the flake register).",
    ),
    setting(
        "workbench.seen-max-calls",
        S,
        "How many calls the hub keeps the record of a range that it sent under an agent's key. A `code read` answers the text every time, whatever this value is.",
    ),
    setting(
        "workbench.format-command",
        S,
        "The command `tx check` runs over the changed files of an agent's overlay (it reads the text on its stdin or its path argument and prints the formatted text); none: not run.",
    ),
    setting(
        "workbench.file-rules-command",
        S,
        "The command `tx check` runs for the project's own file rules over the changed files of an agent's overlay; its output lines are problems; none: not run.",
    ),
    setting(
        "merge.coarse-above",
        S,
        "The size in bytes above which a file's merge is judged by lines (per project, and per stream).",
    ),
    setting(
        "streams.retention-days",
        S,
        "How many days a merged or closed stream is kept before its log is compacted.",
    ),
    setting(
        "streams.mirror-remote",
        S,
        "The one remote the `stream/<task>` mirror branches are pushed to (none: they stay local).",
    ),
    setting(
        "sandbox.proxy-pinned-addresses",
        L,
        "Names the proxies resolve to a fixed address.",
    ),
    setting(
        "search.model-mirror",
        S,
        "Where models come from instead of the Hugging Face host.",
    ),
    setting(
        "search.builtin",
        S,
        "Whether the built-in embedding model indexes.",
    ),
    setting(
        "search.rules",
        S,
        "A project's rules for what is indexed: include, ignore, no-embed.",
    )
    .narrowed(narrow::RULES),
    setting("search.off", S, "Search off for a project.").narrowed(narrow::EITHER),
    setting(
        "search.history-vectors",
        S,
        "Whether the commit messages of a project's history get vectors.",
    ),
    setting(
        "search.base",
        S,
        "The checkout a project's search base is built from.",
    ),
    setting(
        "search.cache-cap",
        S,
        "The bytes of vectors each vector cache keeps.",
    ),
    setting(
        "search.battery-engine",
        S,
        "Whether the local sources embed on battery (default: they do; off, they wait for AC).",
    ),
    setting(
        "search.rerank",
        S,
        "Whether the top of a search is reranked by the local reranker (Qwen3-Reranker, on the GPU).",
    ),
    setting(
        "search.gpus",
        S,
        "Which GPUs the local engine pool uses: all, top:N or ids:DEVICE,...",
    ),
    setting(
        "search.battery-gpu",
        S,
        "What local search does on battery: dgpu (the chosen GPUs, as on AC; the default), igpu (the integrated GPU) or pause (bulk indexing waits for AC).",
    ),
    setting(
        "search.no-gpu",
        S,
        "What a machine with no usable GPU does: cpu, cpu-idle or pack.",
    ),
    setting(
        "search.gpus-noticed",
        S,
        "The set of extra GPUs the one-time notice was answered for.",
    ),
    setting(
        "search.cpu-limit",
        S,
        "The share of the machine's CPUs the engine may use, in percent.",
    ),
    setting(
        "search.memory-limit",
        S,
        "The RAM the engine may use, in MiB.",
    ),
    setting(
        "search.vram-limit",
        S,
        "The video memory the engine may take, in MiB.",
    ),
    setting(
        "search.gpu-busy",
        S,
        "How busy the GPU may be while the engine embeds, in percent.",
    ),
    setting(
        "search.engine.keep-warm",
        S,
        "Whether the local engine stays up between requests: always or on-demand.",
    ),
    setting(
        "search.fresh-ms",
        S,
        "How long a query may embed the edits newer than the vectors, in ms.",
    ),
    setting(
        "search.ignore-rules",
        S,
        "Which files Quick Open and Find list: index or real.",
    ),
    setting("agents.plugins", S, "The plugins that run, in hook order."),
    setting(
        "agents.hook-rules",
        S,
        "The user's hook rules, a list of rule tables.",
    ),
    setting(
        "agents.hook-rules-off",
        S,
        "The ids of hook rules a project switches off.",
    ),
    setting(
        "agents.hook-exempt",
        S,
        "The paths the search-and-edit hook never refuses, as globs.",
    ),
    setting(
        "agents.record-folders",
        S,
        "The project's folders that hold only records of the hub: an agent writes no md file there.",
    ),
    setting(
        "agents.hook-search",
        S,
        "Whether the shell hook refuses searches a drgnx tool answers better: enforce or relaxed.",
    ),
    setting(
        "agents.local-builds",
        S,
        "Whether this machine lets an agent run a build, test or compiler in the shell: allow or deny.",
    ),
    setting(
        "agents.check-command",
        S,
        "The project's check command, as the hook's refusals name it (empty: none).",
    ),
    setting(
        "agents.remote-commands",
        S,
        "The commands that run their work on another machine (the hook lets a build through them).",
    ),
    setting(
        "agents.hook-generators",
        S,
        "The command texts that regenerate files, so the hook reports their changes as a generator's.",
    ),
    setting(
        "agents.hook-stop-decisions",
        S,
        "The agent types whose stop asks for the user's decisions (`main` is the main session).",
    ),
    setting(
        "ai.writing-style",
        S,
        "The writing style every agent session and the chat role gets: a style's name, or empty for none.",
    ),
    setting(
        "retention.outbox-days",
        S,
        "Days an acknowledged or lost outbox row is kept (a pending row never goes).",
    ),
    setting(
        "retention.req-days",
        S,
        "Days the outcome of a command is kept for a replay (at least the clients' retry horizon).",
    ),
    setting(
        "jobs.ended-days",
        S,
        "Days an ended job, with its history, is kept.",
    ),
    setting(
        "retention.job-check-days",
        S,
        "Days an ended check is kept (an open check never goes).",
    ),
    setting(
        "retention.disk-evictions-days",
        S,
        "Days a record of a removal on a runner's disk is kept.",
    ),
    setting(
        "retention.disk-evictions-rows",
        S,
        "The most removal records kept; the oldest go first.",
    ),
    setting(
        "retention.graph-event-days",
        S,
        "Days the resource graph's events are kept (the state before the cut is kept too).",
    ),
    setting(
        "retention.event-days",
        S,
        "Days an event of the work log is kept (questions, answers and decisions never go).",
    ),
    setting(
        "retention.event-rows",
        S,
        "The most events of the work log kept; the oldest unprotected go first.",
    ),
    setting(
        "retention.step-detail-days",
        S,
        "Days the detail of a step of an ended session is kept.",
    ),
    setting(
        "retention.step-days",
        S,
        "Days a step of an ended session is kept (a step a history operation names stays).",
    ),
    setting(
        "retention.spend-days",
        S,
        "Days a spend row is kept as it is; older rows are summed into one row per day, job, task, agent and model.",
    ),
    setting(
        "retention.message-days",
        S,
        "Days a sent message stays in the store; older ones are appended to a monthly archive file first.",
    ),
    setting(
        "retention.answer-days",
        S,
        "Days an answered permission question keeps its command, for the counts of a project's rules (30 or more).",
    ),
    setting(
        "servers.here",
        S,
        "Whether language servers may run on this machine.",
    ),
    setting(
        "servers.idle-stop",
        S,
        "Minutes without a use after which a language server ends.",
    ),
    setting(
        "servers.restarts",
        S,
        "How often in 10 minutes a language server that ended by itself starts again.",
    ),
    setting(
        "servers.wait",
        S,
        "Seconds one question waits for a language server that starts.",
    ),
    setting(
        "servers.each",
        S,
        "By server id: whether it is on, its program and the memory it needs.",
    ),
    setting(
        "servers.project-code",
        S,
        "The project folders whose language servers may run the project's code.",
    ),
];

/// `search.rules`: the table `{include = [GLOB…], ignore = [GLOB…], no-embed = [GLOB…]}` as a layer; any other key is
/// refused.
pub fn search_rules(pairs: Vec<(String, Vec<String>)>) -> villa::Result<hrafn::rules::RuleSet> {
    let mut out = hrafn::rules::RuleSet::default();
    for (key, globs) in pairs {
        match key.as_str() {
            "include" => out.include = globs,
            "ignore" => out.ignore = globs,
            "no-embed" => out.no_embed = globs,
            other => {
                return Err(villa::Error::invalid(format!(
                    "{other:?} is not include, ignore or no-embed"
                )));
            }
        }
    }
    Ok(out)
}

/// The names of [`RUNTIME`].
pub const RUNTIME_NAMES: [&str; RUNTIME.len()] = {
    let mut names = [""; RUNTIME.len()];
    let mut i = 0;
    while i < RUNTIME.len() {
        names[i] = RUNTIME[i].name;
        i += 1;
    }
    names
};

/// The decoded runtime settings: the user's values, or what they fell back to.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RuntimeValues {
    /// The user's profiles (the built-in ones are [`Defaults::profiles`]).
    pub agents_profiles: Vec<AgentProfile>,
    pub agents_default: Option<String>,
    pub agents_mcp: Vec<String>,
    pub agents_routes: Vec<AgentRoute>,
    pub agents_openrouter: Option<OpenRouterRestrictions>,
    pub agents_allow_unsandboxed: bool,
    /// The names an editor module may add to a session's environment (`agents/start`'s `env`).
    pub agents_start_env_names: Vec<String>,
    /// The providers whose shell steps' opens are traced on Linux (`work::trace`).
    pub agents_trace_opens: Vec<String>,
    /// Whether the other CLIs' past sessions are read and indexed (off: `history.db` is deleted).
    pub agents_history: bool,
    /// The CLIs whose past sessions are read: "claude", "codex".
    pub agents_history_providers: Vec<String>,
    pub agents_history_days: u32,
    /// The user's providers, each replacing the preset of its id.
    pub ai_providers: Vec<ProviderEntry>,
    /// The user's role chains (a role not named here has its shipped chain, [`Defaults::roles`]).
    pub ai_roles: Vec<RoleChain>,
    /// `agents.matrix` in the wire's words (`matrix::decode` reads it); null until read.
    pub agents_matrix: Value,
    pub agents_away_after: u64,
    pub agents_wait_refusals: u32,
    pub agents_close_idle_after: u64,
    /// `wait`, `end` or `relaunch`.
    pub agents_after_exit: String,
    pub agents_relaunch_limit: u32,
    /// `agents.programs`: `count` or `refuse` (the gate of the hub).
    pub agents_programs: String,
    /// `agents.outside-manager`: whether a bound outside manager starts hub-run workers (on by default).
    pub agents_outside_manager: bool,
    /// `agents.clear-trigger`, `agents.clear-keep`, `agents.clear-at-least`: the gateway's rule for old tool results.
    pub agents_clear_trigger: u32,
    pub agents_clear_keep: u32,
    pub agents_clear_at_least: u32,
    pub agents_ended_days: u32,
    pub agents_checkpoint_cap: u64,
    pub agents_job_memory: String,
    pub agents_net_hosts: NetHosts,
    pub agents_container_images: Vec<ContainerImage>,
    pub agents_silent_after: SilentAfter,
    pub agents_repeat_limit: u32,
    pub agents_no_progress_tokens: u64,
    pub agents_manager_context: f64,
    /// What a model costs, by model-id prefix or provider name (the forecast's rates).
    pub agents_model_prices: Vec<ModelPrice>,
    /// The browser an agent session gets (an absolute path), or none to find one.
    pub agents_browser_program: Option<String>,
    /// The ports on the sandbox's own loopback that a session with the browser lets its agent and browser connect to
    /// (the agent's own servers).
    pub agents_browser_local_ports: Vec<u16>,
    pub agents_browser_deny_hosts: Vec<String>,
    /// Bytes.
    pub agents_browser_max_message: u64,
    /// Seconds.
    pub agents_browser_idle: u64,
    /// Seconds.
    pub agents_browser_once_window: u64,
    /// The memory cap of a session with its browser (`4G`).
    pub agents_session_memory: String,
    /// Percent (1 to 99) of the session's cap at which the browser is stopped.
    pub agents_browser_memory_high: u32,
    /// Which of a project's jobs may leave this machine: `all`, `heavy` or `none` (per project).
    pub runners_send: String,
    /// The suite or command patterns whose jobs are heavy (per project).
    pub runners_heavy: Vec<String>,
    /// The image a runner runs a project's command jobs in, by digest; none: the job's own (per project).
    pub runners_image: Option<String>,
    /// A project's weight in the queue's fairness (per project).
    pub runners_weight: f64,
    /// `public` or `private` (per project): with the commit on the public origin, what makes a job `public`.
    pub runners_project_visibility: String,
    /// A shared runner may get a project's uncommitted files, once each passes the secret scan (per project).
    pub runners_shared_overlay: bool,
    /// The keys a project's jobs may name, by name (per project): any other is refused at submit.
    pub runners_job_keys: Vec<String>,
    /// The Homebrew packages a project's Mac jobs need, by name (per project): each becomes a `brew:NAME` feature.
    pub runners_mac_tools: Vec<String>,
    /// The toolchains a project's Mac jobs need, as mise pins (per project): each becomes a `tool:NAME@VER` feature,
    /// and a Mac runner installs them all at `add` and `check`.
    pub runners_mac_toolchains: Vec<String>,
    /// The name of a project's read-only deploy key or token for its private origin (per project).
    pub runners_origin_key: Option<String>,
    /// A project's pack overlay: a folder on the user's machine with its own `jobs.toml` (per project).
    pub runners_jobs_overlay: Option<String>,
    /// `jobs.wait-limit`: how long a job may wait for what may never come, seconds (a wait behind other jobs has no
    /// limit: each of them has its own time box).
    pub jobs_wait_limit: u64,
    /// `jobs.quiet-minutes`: how many minutes a running job may show no life before it is called quiet.
    pub jobs_quiet_minutes: u64,
    /// `jobs.checks-shown`: how many ended checks the checks list shows besides the open ones (1 to 200).
    pub jobs_checks_shown: u64,
    /// `jobs.manifests-per-key`: how many manifests one `(stage, unit, fixed part)` keeps (at least 1).
    pub jobs_manifests_per_key: u64,
    /// `jobs.sizing`: the sizing table of the runners' jobs (job-sizing design §5.9) as the user (and a repository,
    /// which may only make the rules safer) wrote it; the queue decodes it (`forseti::SizingSettings::for_machine`).
    pub jobs_sizing: serde_json::Value,
    /// The folder of recorded runs the disk register counts (an absolute path; none: no recordings are counted).
    pub recordings_root: Option<String>,
    /// Whether a folder's record files are adopted (`records/forget-root` turns it off for a project).
    pub records_adopt: bool,
    /// `store.group-limit`: at most this many writes in one commit of a hub store (1 to 4096).
    pub store_group_limit: u64,
    /// `store.work-db-group-limit`: at most this many writes in one commit of work.db (1 to 4096).
    pub store_work_db_group_limit: u64,
    /// Whether only the user closes tasks (an agent's `done` is proposed to the user).
    pub work_only_user_closes: bool,
    /// Whether only the manager writes the loop's records (`dispatch` and `ruling_add`); off by default.
    pub work_loop_records_need_manager: bool,
    /// The branches a merge of the queue lands in (per project).
    pub work_integration_branches: Vec<String>,
    /// How many green runs after a fix prove a flake fixed.
    pub work_flake_proof_runs: u32,
    /// `workbench.seen-max-calls`: the calls after which an agent's seen range is sent in full again.
    pub workbench_seen_max_calls: u32,
    /// `workbench.format-command`: the command `tx check` runs to format the changed files (none: not run). The user's only.
    pub workbench_format_command: Option<String>,
    /// `workbench.file-rules-command`: the command `tx check` runs for the project's file rules (none: not run). The user's only.
    pub workbench_file_rules_command: Option<String>,
    /// `merge.coarse-above`: the bytes above which a file's merge is judged by lines (per project, and per stream).
    pub merge_coarse_above: u64,
    /// `streams.retention-days`: the days a merged or closed stream is kept before its log is compacted.
    pub streams_retention_days: u32,
    /// `streams.mirror-remote`: the one remote the stream mirror branches are pushed to (none: they stay local).
    pub streams_mirror_remote: Option<String>,
    pub sandbox_proxy_pins: ProxyPins,
    /// Where models come from instead of the Hugging Face host.
    pub search_model_mirror: Option<String>,
    /// Whether the built-in embedding model indexes (the floor under any server).
    pub search_builtin: bool,
    /// A project's own rules for what is indexed (the user layer: `include`, `ignore`, `no-embed`), and search off.
    /// Per project ([`overrides::PER_PROJECT`]).
    pub search_rules: hrafn::rules::RuleSet,
    pub search_off: bool,
    /// Whether the commit messages of the history get vectors (default: they do). Per project.
    pub search_history_vectors: bool,
    /// The checkout a project's search base is built from (none: the main checkout). Per project.
    pub search_base: Option<String>,
    /// The bytes of vectors no repo holds that each vector cache keeps (none: twice the held bytes, at least 1 GiB).
    pub search_cache_cap: Option<u64>,
    /// Whether the local sources (the built-in model, the local engine) embed on battery (default: they do). Off when only
    /// `search.battery-gpu = "pause"` is set.
    pub search_battery_engine: bool,
    /// `search.rerank`: Whether the top of a search is reranked by the local reranker (default off: the eval sets it).
    pub search_rerank: bool,
    /// `search.gpus`: Which GPUs the local engine pool uses: `all`, `top:N` or `ids:DEVICE,...` (none: the fastest only, and `doctor` offers the others).
    pub search_gpus: Option<String>,
    /// `search.battery-gpu`: What local search does on battery: `dgpu` (the chosen GPUs, as on AC; the default), `igpu` (the integrated GPU) or `pause` (bulk indexing waits for AC).
    pub search_battery_gpu: Option<String>,
    /// `search.no-gpu`: What a machine with no usable GPU does: `cpu`, `cpu-idle` or `pack` (none: bulk indexing waits for the choice).
    pub search_no_gpu: Option<String>,
    /// `search.gpus-noticed`: The set of extra GPUs the one-time notice was answered for (written by the hub when the user uses or dismisses the notice; a different set shows it once more).
    pub search_gpus_noticed: Option<String>,
    /// `search.cpu-limit`: The share of the machine's CPUs the engine may use, in percent (threads and `cpu.max`).
    pub search_cpu_limit: Option<u32>,
    /// `search.memory-limit`: The RAM the engine may use, in MiB (`memory.max`).
    pub search_memory_limit: Option<u64>,
    /// `search.vram-limit`: The video memory the engine may take, in MiB (sizing and a check before a start).
    pub search_vram_limit: Option<u64>,
    /// `search.gpu-busy`: How busy the GPU may be while the engine embeds, in percent (batches are paced).
    pub search_gpu_busy: Option<u32>,
    /// `search.engine.keep-warm`: Whether the local engine stays up between requests: `always` or `on-demand` (it ends
    /// after five idle minutes). None: `always` (a start is 0.5 to 1.7 s, a warm question 8 to 12 ms: Hrafn Task 33).
    pub search_engine_keep_warm: Option<String>,
    /// `search.fresh-ms`: How long a query may embed the edits newer than the vectors, in ms (none: 150; 0: none).
    pub search_fresh_ms: Option<u64>,
    /// Which files Quick Open, Find and the text search list: `index` (the index's filters) or `real`
    /// (the rows that listed them are switched off: `view/REPLACED.md`).
    pub search_ignore_rules: String,
    /// The plugins that run, in hook order (`agents.plugins`). A project's list replaces it
    /// ([`overrides::PER_PROJECT`]); a plugin runs only when the user approved it too (the hub's `plugins`).
    pub agents_plugins: Vec<String>,
    /// The user's hook rules as a JSON list of rule objects (`agents.hook-rules`), checked by [`hook_rules`]; a
    /// project's rules are added to these.
    pub agents_hook_rules: Value,
    /// The ids of rules a project switches off (`agents.hook-rules-off`).
    pub agents_hook_rules_off: Vec<String>,
    /// The paths `ratatoskr agents hook pre-bash` allows whatever a command does with them (`agents.hook-exempt`):
    /// globs over absolute paths (docs/guide/agents.md, "The hook").
    pub agents_hook_exempt: Vec<String>,
    /// `agents.record-folders`: folders below the project that hold only records of the hub (empty: the rule is off). An
    /// agent writes no md file there (docs/guide/agents.md, "Folders of records").
    pub agents_record_folders: Vec<String>,
    /// `agents.hook-search`: `enforce` (the search verdicts refuse) or `relaxed` (they allow and are logged; the edit
    /// verdicts still refuse).
    pub agents_hook_search: String,
    /// `agents.local-builds`: `allow` or `deny` (this machine lets no agent run a build, test or compiler itself).
    pub agents_local_builds: String,
    /// `agents.check-command`: the project's check command as the hook's refusals name it; empty: none.
    pub agents_check_command: String,
    /// `agents.remote-commands`: the commands that run their work on another machine, by file name.
    pub agents_remote_commands: Vec<String>,
    /// `agents.hook-generators`: the command texts that regenerate files.
    pub agents_hook_generators: Vec<String>,
    /// `agents.hook-stop-decisions`: the agent types whose stop asks for the user's decisions; `main` is the main
    /// session.
    pub agents_hook_stop_decisions: Vec<String>,
    /// `ai.writing-style`: the name of the writing style every agent session and the chat role gets (empty: none).
    pub ai_writing_style: String,
    /// The retention keys (`retention.*` and `jobs.ended-days`): how long the tables that grow keep their rows.
    pub retention: retention::Retention,
    /// The `servers.*` keys: the language servers of the hub.
    pub servers: servers::Servers,
}

/// A hook rule list as the settings hold it, checked by `norn::hooks::parse_rules` (a rule's keys may be written with
/// `-` or `_`); the list with `_` keys. A bad one is its JSON path and why. `null` is no rules.
pub fn hook_rules(v: &Value) -> Result<Value, (String, String)> {
    let fixed = match v {
        Value::Null => json!([]),
        Value::Array(rules) => Value::Array(
            rules
                .iter()
                .map(|r| match r {
                    Value::Object(o) => Value::Object(
                        o.iter()
                            .map(|(k, x)| (k.replace('-', "_"), x.clone()))
                            .collect(),
                    ),
                    other => other.clone(),
                })
                .collect(),
        ),
        other => other.clone(),
    };
    norn::hooks::parse_rules(&fixed).map_err(|e| (e.path, e.message))?;
    Ok(fixed)
}

/// The browser program setting: absolute, or none.
pub(crate) fn check_browser_program(p: &Option<String>) -> villa::Result<()> {
    match p {
        Some(p) if !p.starts_with('/') => Err(villa::Error::invalid(format!(
            "{p:?} is not an absolute path"
        ))),
        _ => Ok(()),
    }
}

/// The writing style setting: its name is checked against the styles folder on a write and on the load of a file, not
/// when it decodes ([`check_style`]).
pub(crate) const STYLE_KEY: &str = "ai.writing-style";

/// The writing style setting: empty (none), or the name of a style that exists (the shipped ones, and the files of the
/// user's `styles` folder); another name is refused with the names that exist.  It lists the folder, so it is not part
/// of decoding (`overrides::from_json` takes any name): `settings/set`, `config/settings` and the load of a settings
/// file call it.
pub(crate) fn check_style(b: &saman::Blocking, name: &str) -> villa::Result<()> {
    styles::of_setting(b, name).map(drop)
}

/// The local ports setting: each 1 to 65535 (a u16 already holds the upper bound).
pub(crate) fn check_browser_ports(ports: &[u16]) -> villa::Result<()> {
    match ports.iter().find(|p| **p == 0) {
        Some(_) => Err(villa::Error::invalid("a port is 1 to 65535, not 0")),
        None => Ok(()),
    }
}

/// A memory cap like `4G` or `512M`: digits (no leading 0) and an optional K, M, G or T.
pub(crate) fn check_memory(m: &str) -> villa::Result<()> {
    let digits = m.strip_suffix(['K', 'M', 'G', 'T']).unwrap_or(m);
    let ok = !digits.is_empty()
        && !digits.starts_with('0')
        && digits.bytes().all(|b| b.is_ascii_digit());
    if ok {
        Ok(())
    } else {
        Err(villa::Error::invalid(format!(
            "{m:?} is not a size like \"4G\" or \"512M\""
        )))
    }
}

/// The high mark: a percent from 1 to 99.
pub(crate) fn check_memory_high(n: u32) -> villa::Result<()> {
    if (1..=99).contains(&n) {
        Ok(())
    } else {
        Err(villa::Error::invalid(format!(
            "{n} is not a percent from 1 to 99"
        )))
    }
}

/// The browser max message: at least 1 byte.
pub(crate) fn check_max_message(n: u64) -> villa::Result<()> {
    if n >= 1 {
        Ok(())
    } else {
        Err(villa::Error::invalid("a message limit is at least 1 byte"))
    }
}

/// One entry of `agents.container-images`: a name and its image reference pinned by digest (the shared podman
/// argv's type).
pub use jord::linux::podman::ContainerImage;

/// `agents.net-hosts`: the hosts (`host:port`) a granted network reaches, per tier name, in order.
pub type NetHosts = Vec<(String, Vec<String>)>;

/// `agents.silent-after`: seconds without an update per kind of work, in order.
pub type SilentAfter = Vec<(String, u64)>;

/// `sandbox.proxy-pinned-addresses`: the names the proxies (a session's provider proxy, a container job's)
/// resolve to a fixed address instead of asking DNS, in order.
pub type ProxyPins = Vec<(String, std::net::IpAddr)>;

/// One row of `agents.model-prices`: US dollars per million tokens for a model-id prefix or a provider name.  A
/// cache price left out is the input price (as OpenRouter documents for a missing cache price).
#[derive(Clone, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct ModelPrice {
    /// The table key.
    #[serde(skip)]
    pub key: String,
    #[serde(rename = "in")]
    pub input: f64,
    #[serde(rename = "out")]
    pub output: f64,
    pub cache_read: Option<f64>,
    pub write_5m: Option<f64>,
    pub write_1h: Option<f64>,
    /// The date the row was read off the provider's page (`2026-11-01`).
    pub as_of: Option<String>,
}

/// The rows of the price table with their keys, each price a finite number of 0 or more.
pub(crate) fn prices(pairs: Vec<(String, ModelPrice)>) -> villa::Result<Vec<ModelPrice>> {
    pairs
        .into_iter()
        .map(|(key, mut p)| {
            p.key = key;
            let all = [
                Some(p.input),
                Some(p.output),
                p.cache_read,
                p.write_5m,
                p.write_1h,
            ];
            match all
                .into_iter()
                .flatten()
                .find(|x| !(x.is_finite() && *x >= 0.0))
            {
                Some(_) => Err(villa::Error::invalid(format!(
                    "{}: a price is dollars per million tokens, a number of 0 or more",
                    p.key
                ))),
                None => Ok(p),
            }
        })
        .collect()
}

/// An `agents.matrix` value that is valid, as a message when it is not.
pub(crate) fn check_matrix(v: &Value) -> villa::Result<()> {
    matrix::decode(v).map(drop)
}

impl RuntimeValues {
    /// The profile names an agent may start on: the user's, then the built-in ones, each name once.
    pub fn profile_names(&self) -> Vec<&str> {
        let mut names: Vec<&str> = Vec::new();
        for p in self.agents_profiles.iter().chain(&defaults().profiles) {
            if !names.contains(&p.name.as_str()) {
                names.push(&p.name);
            }
        }
        names
    }
}

pub(crate) fn images(pairs: Vec<(String, String)>) -> Vec<ContainerImage> {
    pairs
        .into_iter()
        .map(|(name, image)| ContainerImage { name, image })
        .collect()
}

/// The shipped defaults, read once from [`DEFAULTS`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Defaults {
    /// The default of every runtime setting.
    pub values: RuntimeValues,
    /// The same, as JSON by setting name: the `built-in` level of the stack.
    pub json: std::collections::BTreeMap<&'static str, Value>,
    /// `ai.presets`: the providers drgnx knows without configuration.
    pub presets: Vec<ProviderEntry>,
    /// `ai.default-roles`: each role's chain when nobody names one.
    pub roles: Vec<RoleChain>,
    /// `agents.builtin-profiles`.
    pub profiles: Vec<AgentProfile>,
    /// What did not read (none in a shipped build: `defaults_parse` holds it so).
    pub problems: Vec<String>,
}

/// The shipped defaults.
pub fn defaults() -> &'static Defaults {
    static D: OnceLock<Defaults> = OnceLock::new();
    D.get_or_init(|| parse_defaults(DEFAULTS))
}

/// The value at the dotted KEY (`agents.profiles`) of a TOML document read as JSON.
fn at<'a>(root: &'a Value, key: &str) -> Option<&'a Value> {
    key.split('.').try_fold(root, |v, seg| v.get(seg))
}

/// TEXT (a `defaults.toml`) as [`Defaults`]; what does not read is a problem, and its part stays empty.
pub fn parse_defaults(text: &str) -> Defaults {
    let mut d = Defaults::default();
    let root = match skipan::parse_toml(text) {
        Ok(r) => r,
        Err(e) => {
            d.problems.push(format!("defaults.toml: {e}"));
            return d;
        }
    };
    fn list<T: serde::de::DeserializeOwned>(
        root: &Value,
        key: &str,
        name: &str,
        set: impl Fn(&mut T, String),
        problems: &mut Vec<String>,
    ) -> Vec<T> {
        let Some(Value::Array(items)) = at(root, key) else {
            problems.push(format!("defaults.toml: {key} is not a list of tables"));
            return Vec::new();
        };
        let mut out = Vec::new();
        for item in items {
            match serde_json::from_value::<T>(item.clone()) {
                Ok(mut t) => {
                    if let Some(n) = item.get(name).and_then(Value::as_str) {
                        set(&mut t, n.to_string());
                    }
                    out.push(t);
                }
                Err(e) => problems.push(format!("defaults.toml: {key}: {e}")),
            }
        }
        out
    }
    d.presets = list(
        &root,
        "ai.presets",
        "id",
        |p: &mut ProviderEntry, n| p.id = n,
        &mut d.problems,
    );
    d.roles = list(
        &root,
        "ai.default-roles",
        "role",
        |_: &mut RoleChain, _| {},
        &mut d.problems,
    );
    d.profiles = list(
        &root,
        "agents.builtin-profiles",
        "name",
        |p: &mut AgentProfile, n| p.name = n,
        &mut d.problems,
    );
    for s in RUNTIME {
        let v = at(&root, s.name).cloned().unwrap_or(Value::Null);
        if let Err(e) = overrides::from_json(s.name, &v, &mut d.values) {
            d.problems
                .push(format!("defaults.toml: {}: {}", s.name, e.message));
        }
        d.json.insert(s.name, v);
    }
    d
}

/// Whether NAME is a runtime setting that falls back to its shipped default.
pub fn strict(name: &str) -> bool {
    RUNTIME
        .iter()
        .any(|s| s.name == name && s.on_error == OnError::Strict)
}
