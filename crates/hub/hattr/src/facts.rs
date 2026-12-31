//! The facts of the hub's runtime settings for the settings page: each key's title, group, unit, reach and kind of
//! control. A key of [`crate::RUNTIME`] has one row here; the words of its row are its doc.
//! `tests::every_key_of_the_hub_has_its_facts` holds the two lists together.

use serde_json::Value;
use skipan::{FactKind, Facts, Reach, Settings};

/// The keys whose value is a table or a list of tables.
const TABLES: &[&str] = &[
    "agents.profiles",
    "agents.routes",
    "agents.openrouter",
    "ai.providers",
    "ai.roles",
    "agents.matrix",
    "agents.net-hosts",
    "agents.container-images",
    "agents.silent-after",
    "agents.model-prices",
    "jobs.sizing",
    "sandbox.proxy-pinned-addresses",
    "search.rules",
    "agents.hook-rules",
    "servers.each",
];

/// The keys with no shipped value that hold a whole number; every other one with no value holds text.
const UNSET_INTS: &[&str] = &[
    "search.cache-cap",
    "search.cpu-limit",
    "search.memory-limit",
    "search.vram-limit",
    "search.gpu-busy",
    "search.fresh-ms",
];

/// The keys that are none by default: `settings/defaults.toml` has no value for them, and it has one for every other
/// row. `cargo xtask standards` reads this list from the source (rule `setting-facts`); a test holds it to the file.
#[cfg(test)]
const UNSET: &[&str] = &[
    "agents.default",
    "agents.openrouter",
    "agents.browser-program",
    "runners.image",
    "runners.origin-key",
    "runners.jobs-overlay",
    "recordings.root",
    "workbench.format-command",
    "workbench.file-rules-command",
    "streams.mirror-remote",
    "search.model-mirror",
    "search.base",
    "search.cache-cap",
    "search.gpus",
    "search.no-gpu",
    "search.gpus-noticed",
    "search.cpu-limit",
    "search.memory-limit",
    "search.vram-limit",
    "search.gpu-busy",
    "search.engine.keep-warm",
    "search.fresh-ms",
];

/// What the value of key NAME with the shipped value DEFAULT looks like.
fn kind_of(name: &str, default: Option<&Value>) -> FactKind {
    if TABLES.contains(&name) {
        return FactKind::Table;
    }
    match default {
        Some(Value::Bool(_)) => FactKind::Bool,
        Some(Value::Number(n)) if n.is_f64() => FactKind::Float,
        Some(Value::Number(_)) => FactKind::Int,
        Some(Value::Array(_)) => FactKind::List,
        Some(Value::Object(_)) => FactKind::Table,
        Some(Value::String(_)) => FactKind::Str,
        Some(Value::Null) | None if UNSET_INTS.contains(&name) => FactKind::Int,
        Some(Value::Null) | None => FactKind::Str,
    }
}

/// One row: the key, its title, group, unit (empty: none) and whether a project can have a value of its own.
pub struct Row {
    pub name: &'static str,
    pub title: &'static str,
    pub group: &'static str,
    pub unit: &'static str,
    pub per_project: bool,
}

const fn row(
    name: &'static str,
    title: &'static str,
    group: &'static str,
    unit: &'static str,
    per_project: bool,
) -> Row {
    Row {
        name,
        title,
        group,
        unit,
        per_project,
    }
}

#[rustfmt::skip]
pub const ROWS: &[Row] = &[
    row("agents.profiles", "Agent profiles", "Agents", "", false),
    row("agents.programs", "What a program of an agent may call", "Agents", "", false),
    row("agents.default", "Default agent", "Agents", "", false),
    row("agents.mcp", "MCP servers for agents", "Agents", "", false),
    row("agents.routes", "Profiles for each job role", "Agents", "", false),
    row("agents.openrouter", "OpenRouter providers for agents", "AI", "", false),
    row("agents.allow-unsandboxed", "Allow agents with no sandbox", "Agents", "", false),
    row("agents.start-env-names", "Names a module may add to an agent", "Agents", "", false),
    row("agents.trace-opens", "Trace the files that shell steps open", "Agents", "", false),
    row("agents.history", "Read past sessions of other programs", "Agents", "", false),
    row("agents.history-days", "Days of past sessions to read", "Agents", "days", false),
    row("agents.history-providers", "Programs whose past sessions are read", "Agents", "", false),
    row("ai.providers", "AI providers", "AI", "", false),
    row("ai.roles", "Models for each role", "AI", "", false),
    row("agents.matrix", "What agents may do", "Agents", "", false),
    row("agents.away-after", "Away after", "Agents", "s", false),
    row("agents.wait-refusals", "Refusals an agent waits out", "Agents", "", false),
    row("agents.close-idle-after", "Close an idle session after", "Agents", "s", false),
    row("agents.after-exit", "When an agent exits", "Agents", "", false),
    row("agents.relaunch-limit", "Relaunches in ten minutes", "Agents", "", false),
    row("agents.outside-manager", "An outside manager may start workers", "Agents", "", false),
    row("agents.clear-trigger", "Clear old tool results from", "Agents", "tokens", false),
    row("agents.clear-keep", "Tool results that stay", "Agents", "", false),
    row("agents.clear-at-least", "Least tokens a clear must free", "Agents", "tokens", false),
    row("agents.ended-days", "Days an ended agent stays listed", "Agents", "days", false),
    row("agents.checkpoint-cap", "Most checkpoint data for a session", "Agents", "bytes", false),
    row("agents.job-memory", "Memory cap of a container job", "Agents", "", false),
    row("agents.net-hosts", "Hosts a granted network reaches", "Agents", "", false),
    row("agents.container-images", "Images of container jobs", "Agents", "", false),
    row("agents.silent-after", "Silent after", "Agents", "s", false),
    row("agents.repeat-limit", "Most repeats of one step", "Agents", "", false),
    row("agents.no-progress-tokens", "Stop after tokens with no progress", "Agents", "tokens", false),
    row("agents.manager-context", "A manager hands over at", "Agents", "%", false),
    row("agents.model-prices", "Prices of models", "AI", "", false),
    row("agents.browser-program", "Browser for agents", "Agents", "", false),
    row("agents.browser-local-ports", "Local ports the browser may reach", "Agents", "", false),
    row("agents.browser-deny-hosts", "Hosts the browser may not reach", "Agents", "", false),
    row("agents.browser-max-message", "Largest browser message", "Agents", "bytes", false),
    row("agents.browser-idle", "Stop an idle browser after", "Agents", "s", false),
    row("agents.browser-once-window", "A once approval holds for", "Agents", "s", false),
    row("agents.session-memory", "Memory cap of a session with a browser", "Agents", "", false),
    row("agents.browser-memory-high", "Stop the browser at", "Agents", "%", false),
    row("runners.send", "Jobs that may leave this machine", "Runners", "", true),
    row("runners.heavy", "Jobs that are heavy", "Runners", "", true),
    row("runners.image", "Image of a project's jobs", "Runners", "", true),
    row("runners.weight", "A project's share of the queue", "Runners", "", true),
    row("runners.project-visibility", "Project visibility", "Runners", "", true),
    row("runners.shared-overlay", "A shared runner may get uncommitted files", "Runners", "", true),
    row("runners.job-keys", "Keys a project's jobs may name", "Runners", "", true),
    row("runners.mac-tools", "Homebrew packages of Mac jobs", "Runners", "", true),
    row("runners.mac-toolchains", "Toolchains of Mac jobs", "Runners", "", true),
    row("runners.origin-key", "Deploy key of the private origin", "Runners", "", true),
    row("runners.jobs-overlay", "Folder of the project's own jobs", "Runners", "", true),
    row("jobs.wait-limit", "Longest wait for what may never come", "Runners", "s", false),
    row("jobs.quiet-minutes", "Call a job quiet after", "Runners", "minutes", false),
    row("jobs.manifests-per-key", "Recorded reads kept for a unit", "Runners", "", false),
    row("jobs.checks-shown", "Ended checks listed", "Runners", "", false),
    row("jobs.sizing", "How runners size a job", "Runners", "", false),
    row("recordings.root", "Folder of recorded runs", "Storage", "", false),
    row("records.adopt", "Adopt record files of a folder", "Workbench", "", true),
    row("store.group-limit", "Writes in one commit of a store", "Storage", "", false),
    row("store.work-db-group-limit", "Writes in one commit of work.db", "Storage", "", false),
    row("work.only-user-closes", "Only you close tasks", "Workbench", "", true),
    row("work.loop-records-need-manager", "Only the manager writes loop records", "Workbench", "", false),
    row("work.integration-branches", "Branches the merge queue lands in", "Workbench", "", true),
    row("work.flake-proof-runs", "Green runs that prove a flake fixed", "Workbench", "", false),
    row("workbench.seen-max-calls", "Calls whose sent ranges are kept", "Workbench", "", false),
    row("workbench.format-command", "Format command of a check", "Workbench", "", true),
    row("workbench.file-rules-command", "File rules command of a check", "Workbench", "", true),
    row("merge.coarse-above", "Merge by lines above", "Files", "bytes", true),
    row("streams.retention-days", "Days a closed stream is kept", "Storage", "days", false),
    row("streams.mirror-remote", "Remote of stream branches", "Files", "", false),
    row("sandbox.proxy-pinned-addresses", "Fixed addresses for proxy names", "Agents", "", false),
    row("search.model-mirror", "Mirror for models", "Search", "", false),
    row("search.builtin", "Use the built-in embedding model", "Search", "", false),
    row("search.rules", "What is indexed", "Search", "", true),
    row("search.off", "Search off", "Search", "", true),
    row("search.history-vectors", "Index commit messages by meaning", "Search", "", true),
    row("search.base", "Checkout of the search base", "Search", "", true),
    row("search.cache-cap", "Most data of each vector cache", "Search", "bytes", false),
    row("search.battery-engine", "Embed on battery", "Search", "", false),
    row("search.rerank", "Rerank the top results", "Search", "", false),
    row("search.gpus", "GPUs of the local engine", "Search", "", false),
    row("search.battery-gpu", "Local search on battery", "Search", "", false),
    row("search.no-gpu", "A machine with no GPU", "Search", "", false),
    row("search.gpus-noticed", "Extra GPUs already asked about", "Search", "", false),
    row("search.cpu-limit", "Most CPU of the engine", "Search", "%", false),
    row("search.memory-limit", "Most memory of the engine", "Search", "MiB", false),
    row("search.vram-limit", "Most video memory of the engine", "Search", "MiB", false),
    row("search.gpu-busy", "Most GPU load while embedding", "Search", "%", false),
    row("search.engine.keep-warm", "Keep the engine up", "Search", "", false),
    row("search.fresh-ms", "Longest wait for new edits in a search", "Search", "ms", false),
    row("search.ignore-rules", "Files that Quick Open lists", "Search", "", false),
    row("agents.plugins", "Plugins that run", "Extensions", "", false),
    row("agents.hook-rules", "Your hook rules", "Agents", "", false),
    row("agents.hook-rules-off", "Hook rules that are off", "Agents", "", true),
    row("agents.hook-exempt", "Paths the search hook never refuses", "Agents", "", true),
    row("agents.record-folders", "Folders that hold only hub records", "Agents", "", true),
    row("agents.hook-search", "The search hook", "Agents", "", false),
    row("agents.local-builds", "Agents may build on this machine", "Agents", "", false),
    row("agents.check-command", "The project's check command", "Agents", "", true),
    row("agents.remote-commands", "Commands that run elsewhere", "Agents", "", true),
    row("agents.hook-generators", "Commands that generate files", "Agents", "", true),
    row("agents.hook-stop-decisions", "Agents that ask for decisions at stop", "Agents", "", false),
    row("ai.writing-style", "Writing style", "AI", "", false),
    row("retention.outbox-days", "Keep sent outbox rows for", "Storage", "days", false),
    row("retention.req-days", "Keep command outcomes for", "Storage", "days", false),
    row("jobs.ended-days", "Keep ended jobs for", "Storage", "days", false),
    row("retention.job-check-days", "Keep ended checks for", "Storage", "days", false),
    row("retention.disk-evictions-days", "Keep removal records for", "Storage", "days", false),
    row("retention.disk-evictions-rows", "Most removal records", "Storage", "rows", false),
    row("retention.graph-event-days", "Keep graph events for", "Storage", "days", false),
    row("retention.event-days", "Keep work events for", "Storage", "days", false),
    row("retention.event-rows", "Most work events", "Storage", "rows", false),
    row("retention.step-detail-days", "Keep the detail of a step for", "Storage", "days", false),
    row("retention.step-days", "Keep the steps of an agent for", "Storage", "days", false),
    row("retention.spend-days", "Keep each spend row for", "Storage", "days", false),
    row("retention.message-days", "Keep messages in the store for", "Storage", "days", false),
    row("retention.answer-days", "Keep the command of an answered question for", "Storage", "days", false),
    row("servers.here", "Language servers may run here", "Editor", "", false),
    row("servers.idle-stop", "Stop an idle language server after", "Editor", "minutes", false),
    row("servers.restarts", "Restarts of a language server", "Editor", "", false),
    row("servers.wait", "Longest wait for a language server", "Editor", "s", false),
    row("servers.each", "Language servers", "Editor", "", false),
    row("servers.project-code", "Projects whose servers may run their code", "Editor", "", false),
];

/// Gives each key of [`ROWS`] that STACK defines its facts, with the doc of its [`crate::RuntimeSetting`].
pub(crate) fn set_all(stack: &Settings) {
    let defaults = crate::defaults();
    for r in ROWS {
        let doc = crate::RUNTIME
            .iter()
            .find(|s| s.name == r.name)
            .map(|s| s.doc);
        let facts = Facts {
            title: r.title.to_owned(),
            group: r.group.to_owned(),
            words: String::new(),
            unit: r.unit.to_owned(),
            choices: Vec::new(),
            reach: if r.per_project {
                Reach::Project
            } else {
                Reach::App
            },
            doc: doc.unwrap_or_default().to_owned(),
            min: None,
            max: None,
            kind: kind_of(r.name, defaults.json.get(r.name)),
        };
        // a row whose key the stack does not define is a fault for the test below, not for a start
        if let Err(e) = stack.set_facts(r.name, facts) {
            tracing::debug!("no facts for {}: {e}", r.name);
        }
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (memory only).
    use super::*;

    #[test]
    fn every_key_of_the_hub_has_its_facts() {
        assert_eq!(ROWS.len(), crate::RUNTIME.len());
        for s in crate::RUNTIME {
            let rows: Vec<&Row> = ROWS.iter().filter(|r| r.name == s.name).collect();
            assert_eq!(rows.len(), 1, "{}", s.name);
            assert!(!rows[0].title.is_empty(), "{}", s.name);
            assert!(skipan::GROUPS.contains(&rows[0].group), "{}", s.name);
        }
    }

    /// Catches: a key that ships no value and is not said to be none by default, which `cargo xtask standards` reports.
    #[test]
    fn the_keys_with_no_shipped_value_are_the_unset_ones() {
        let defaults = crate::defaults();
        for r in ROWS {
            let none = defaults.json.get(r.name).is_none_or(Value::is_null);
            assert_eq!(none, UNSET.contains(&r.name), "{}", r.name);
        }
    }

    #[test]
    fn every_key_of_the_hub_and_of_disk_has_its_facts() {
        let stack = Settings::new();
        crate::disk::define(&stack);
        for k in crate::disk::keys() {
            let f = stack.facts(&k.name).unwrap_or_else(|| panic!("{}", k.name));
            assert!(!f.title.is_empty() && !f.doc.is_empty(), "{}", k.name);
        }
        assert!(ROWS.iter().all(|r| !r.title.is_empty()));
    }
}
