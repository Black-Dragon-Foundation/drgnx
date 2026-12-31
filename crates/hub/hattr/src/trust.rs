//! What a repository may not set: every runtime setting classified, for the `project` level (the committed
//! `.drgnx/settings.toml`).
//!
//! A repository is not the user. Its file may not change what an agent or a job runs, the sandbox, the providers and
//! their keys, the grants, a runner or a machine resource, nor name a path outside the project. The loader skips such a
//! key with one notice; the user's own levels (`user`, `machine`, `project-local`) are not restricted. The reasons are
//! in `docs/guide/settings.md`.

use skipan::Rule;

/// What the `project` level does with a setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trust {
    /// A repository may set it.
    Allowed,
    /// A repository never sets it.
    Deny,
    /// A repository may set it, to a path inside the project.
    InsideProject,
}

use Trust::{Allowed as A, Deny as D, InsideProject as P};

/// Every runtime setting, its class and the reason.
pub const CLASSES: &[(&str, Trust, &str)] = &[
    (
        "agents.profiles",
        D,
        "what an agent runs: a command and its environment",
    ),
    ("agents.default", D, "picks which profile an agent runs"),
    ("agents.mcp", D, "what an agent runs: the servers it gets"),
    ("agents.routes", D, "picks which profile does a job's role"),
    (
        "agents.openrouter",
        D,
        "decides where an agent's requests, and the user's key, go",
    ),
    ("agents.allow-unsandboxed", D, "turns the sandbox off"),
    (
        "agents.start-env-names",
        D,
        "lets an agent start with chosen environment variables",
    ),
    ("agents.trace-opens", D, "what the sandbox traces"),
    (
        "agents.history",
        D,
        "reads and indexes the other CLIs' past sessions, which are the user's",
    ),
    ("agents.history-days", A, "how far back history reaches"),
    (
        "agents.history-providers",
        D,
        "chooses whose sessions are read",
    ),
    ("ai.providers", D, "where requests, and the user's keys, go"),
    ("ai.roles", D, "which provider answers a role"),
    (
        "agents.matrix",
        D,
        "the grants matrix: what an agent may do unasked",
    ),
    ("agents.away-after", A, "pacing of the project's own agents"),
    (
        "agents.wait-refusals",
        A,
        "pacing of the project's own agents",
    ),
    (
        "agents.close-idle-after",
        A,
        "pacing of the project's own agents",
    ),
    (
        "agents.after-exit",
        D,
        "a spend guard: relaunch starts agents unasked",
    ),
    (
        "agents.relaunch-limit",
        D,
        "a spend guard: a repository may not raise it",
    ),
    (
        "agents.programs",
        D,
        "decides what a program of an agent may do",
    ),
    (
        "agents.outside-manager",
        D,
        "decides whether an outside agent starts hub-run workers",
    ),
    (
        "agents.clear-trigger",
        D,
        "decides what the gateway cuts from an agent's context",
    ),
    (
        "agents.clear-keep",
        D,
        "decides what the gateway cuts from an agent's context",
    ),
    (
        "agents.clear-at-least",
        D,
        "decides what the gateway cuts from an agent's context",
    ),
    (
        "agents.ended-days",
        A,
        "how long ended sessions stay in the list",
    ),
    (
        "agents.checkpoint-cap",
        A,
        "pacing of the project's own agents",
    ),
    ("agents.net-hosts", D, "the hosts a granted network reaches"),
    ("agents.container-images", D, "the images a job runs in"),
    (
        "agents.silent-after",
        A,
        "pacing of the project's own agents",
    ),
    (
        "agents.repeat-limit",
        D,
        "a spend guard: a repository may not raise it",
    ),
    (
        "agents.no-progress-tokens",
        D,
        "a spend guard: a repository may not raise it",
    ),
    ("agents.manager-context", A, "when a manager hands over"),
    (
        "agents.model-prices",
        D,
        "the prices the budgets count with",
    ),
    (
        "agents.browser-program",
        D,
        "a program outside the project by nature",
    ),
    (
        "agents.browser-local-ports",
        D,
        "the local ports an agent's browser may reach",
    ),
    (
        "agents.browser-deny-hosts",
        D,
        "the hosts an agent's browser may not reach",
    ),
    (
        "agents.browser-max-message",
        A,
        "a size limit on what the browser returns",
    ),
    ("agents.browser-idle", A, "pacing of the browser"),
    ("agents.browser-once-window", A, "pacing of the browser"),
    (
        "agents.session-memory",
        D,
        "a resource limit of the machine",
    ),
    (
        "agents.browser-memory-high",
        D,
        "a resource limit of the machine",
    ),
    ("agents.job-memory", D, "a resource limit of the machine"),
    (
        "agents.plugins",
        D,
        "what an agent runs: the plugins in its hooks",
    ),
    ("agents.hook-rules", D, "what an agent runs: hook rules"),
    (
        "agents.hook-rules-off",
        D,
        "switches off the user's hook rules",
    ),
    (
        "agents.hook-exempt",
        A,
        "a project's own logs and scratch files",
    ),
    (
        "agents.record-folders",
        A,
        "only narrows what an agent writes in the project",
    ),
    (
        "agents.hook-search",
        D,
        "switches the shell hook's search rules off",
    ),
    (
        "agents.local-builds",
        D,
        "decides whether an agent may build on this machine",
    ),
    (
        "agents.check-command",
        D,
        "a command the hook's refusals tell an agent to run",
    ),
    (
        "agents.remote-commands",
        D,
        "names the commands the hook lets a build through",
    ),
    (
        "agents.hook-generators",
        D,
        "names the commands whose file changes the hook reports as a generator's",
    ),
    (
        "agents.hook-stop-decisions",
        D,
        "chooses which agents are asked for decisions at their stop",
    ),
    ("runners.send", D, "sends jobs to other machines"),
    ("runners.heavy", D, "decides which jobs leave the machine"),
    ("runners.image", D, "the image a runner uses"),
    ("runners.weight", D, "how a job is weighed for a runner"),
    (
        "runners.project-visibility",
        D,
        "what a runner sees of a project",
    ),
    ("runners.shared-overlay", D, "what a runner shares"),
    ("runners.job-keys", D, "the keys a job may name"),
    ("runners.mac-tools", D, "what runs on a Mac runner"),
    ("runners.mac-toolchains", D, "what runs on a Mac runner"),
    ("runners.origin-key", D, "the key a runner trusts"),
    ("runners.jobs-overlay", D, "what a runner's jobs overlay"),
    (
        "jobs.wait-limit",
        D,
        "how long the machine's queue holds a job",
    ),
    (
        "jobs.quiet-minutes",
        D,
        "when the machine's queue calls a running job quiet",
    ),
    (
        "jobs.manifests-per-key",
        D,
        "how many manifests of recorded reads the machine's job store keeps",
    ),
    (
        "jobs.checks-shown",
        D,
        "how many ended checks the checks list shows",
    ),
    (
        "jobs.sizing",
        A,
        "a team's choice to make the sizing rules safer (the queue ignores a less safe value)",
    ),
    ("recordings.root", D, "a folder outside the project"),
    (
        "records.adopt",
        A,
        "a team's choice about its own record files",
    ),
    (
        "store.group-limit",
        D,
        "how the machine's hub stores commit",
    ),
    (
        "store.work-db-group-limit",
        D,
        "how the machine's work.db commits",
    ),
    (
        "work.only-user-closes",
        D,
        "decides who may close the user's tasks",
    ),
    (
        "work.loop-records-need-manager",
        D,
        "decides who may write the loop's records",
    ),
    (
        "work.integration-branches",
        A,
        "a team's choice of the branches its merges land in",
    ),
    (
        "work.flake-proof-runs",
        A,
        "how many green runs prove a flake fixed",
    ),
    (
        "workbench.seen-max-calls",
        D,
        "how many calls the hub trusts what it told an agent; a repository's file never sets it",
    ),
    (
        "workbench.format-command",
        D,
        "a command the hub runs on your machine; a repository's file never names it",
    ),
    (
        "workbench.file-rules-command",
        D,
        "a command the hub runs on your machine; a repository's file never names it",
    ),
    (
        "merge.coarse-above",
        A,
        "a team's choice of the size above which a merge is judged by lines",
    ),
    (
        "streams.retention-days",
        D,
        "how long the hub keeps the logs of merged and closed streams",
    ),
    (
        "streams.mirror-remote",
        D,
        "the one remote the stream mirror branches are pushed to; a repository's file never names it",
    ),
    (
        "sandbox.proxy-pinned-addresses",
        D,
        "what the sandbox's proxies reach",
    ),
    ("search.model-mirror", D, "where models are downloaded from"),
    (
        "search.builtin",
        A,
        "whether the built-in model embeds the project",
    ),
    (
        "search.rules",
        A,
        "the project's own include, ignore and no-embed lists",
    ),
    ("search.off", A, "search off for the project"),
    (
        "search.history-vectors",
        A,
        "whether the commit messages of the project's history get vectors",
    ),
    (
        "search.base",
        P,
        "the checkout the search base is built from",
    ),
    ("search.cache-cap", D, "a resource limit of the machine"),
    ("search.battery-engine", D, "a machine's power choice"),
    ("search.rerank", D, "a machine's search choice (its GPU)"),
    ("search.gpus", D, "a machine's GPU choice"),
    ("search.battery-gpu", D, "a machine's GPU choice"),
    ("search.no-gpu", D, "a machine's GPU choice"),
    ("search.gpus-noticed", D, "what the user answered"),
    ("search.cpu-limit", D, "a resource limit of the machine"),
    ("search.memory-limit", D, "a resource limit of the machine"),
    ("search.vram-limit", D, "a resource limit of the machine"),
    ("search.gpu-busy", D, "a resource limit of the machine"),
    (
        "search.engine.keep-warm",
        D,
        "a resource limit of the machine",
    ),
    ("search.fresh-ms", D, "a resource limit of the machine"),
    (
        "search.ignore-rules",
        D,
        "whether dot paths and secret-looking names are left out of the index",
    ),
    (
        "ai.writing-style",
        A,
        "a team's choice among the styles that exist: it adds no text",
    ),
    ("retention.outbox-days", D, "what the hub's stores keep"),
    ("retention.req-days", D, "what the hub's stores keep"),
    ("jobs.ended-days", D, "what the hub's stores keep"),
    ("retention.job-check-days", D, "what the hub's stores keep"),
    (
        "retention.disk-evictions-days",
        D,
        "what the hub's stores keep",
    ),
    (
        "retention.disk-evictions-rows",
        D,
        "what the hub's stores keep",
    ),
    (
        "retention.graph-event-days",
        D,
        "what the hub's stores keep",
    ),
    ("retention.event-days", D, "what the hub's stores keep"),
    ("retention.event-rows", D, "what the hub's stores keep"),
    (
        "retention.step-detail-days",
        D,
        "what the hub's stores keep",
    ),
    ("retention.step-days", D, "what the hub's stores keep"),
    ("retention.spend-days", D, "what the hub's stores keep"),
    ("retention.message-days", D, "what the hub's stores keep"),
    ("retention.answer-days", D, "what the hub's stores keep"),
    ("servers.here", D, "starts programs on this machine"),
    ("servers.idle-stop", D, "a resource limit of the machine"),
    ("servers.restarts", D, "a resource limit of the machine"),
    ("servers.wait", D, "a resource limit of the machine"),
    ("servers.each", D, "names the program that a server is"),
    (
        "servers.project-code",
        D,
        "lets a server run the project's code",
    ),
    ("tiles.layouts", D, "the user's own windows"),
    ("tiles.resize-step", A, "how far a key moves an edge"),
    (
        "terminal.scrollback-lines",
        D,
        "a resource limit of the machine",
    ),
    (
        "terminal.clipboard-write",
        D,
        "lets a program write the user's clipboard",
    ),
    ("terminal.close-on-exit", A, "when a tab closes"),
    ("terminal.editor-keys", D, "the user's own keys"),
    ("scm.graph-commits", A, "how long a list is"),
];

/// The settings a repository's file may not set, or only to a path inside the project (`TRUST_KEYS`).
pub fn trust_keys() -> impl Iterator<Item = (&'static str, Trust)> {
    CLASSES
        .iter()
        .filter(|(_, t, _)| *t != Trust::Allowed)
        .map(|(k, t, _)| (*k, *t))
}

/// The settings a repository's file may never set (those a path may not rescue).
pub fn denied_keys() -> impl Iterator<Item = &'static str> {
    trust_keys()
        .filter(|(_, t)| *t == Trust::Deny)
        .map(|(k, _)| k)
}

/// Whether setting NAME is a trust key: an override of it asks the user.
pub fn is_trust_key(name: &str) -> bool {
    trust_keys().any(|(k, _)| k == name)
}

/// The rules of the `project` level.
pub fn rules() -> Vec<Rule> {
    trust_keys()
        .map(|(k, t)| match t {
            Trust::InsideProject => Rule::InsideProject(k.to_string()),
            _ => Rule::Deny(k.to_string()),
        })
        // the disk keys: a repository may only lower (`crate::disk`)
        .chain(crate::disk::rules())
        .collect()
}
