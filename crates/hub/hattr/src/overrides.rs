//! The editor's values of the runtime settings (`config/settings`, unified settings Task 21; docs/develop/hub.md,
//! "Settings"): the Lisp the editor runs and the workspaces it opened hold values `settings.el` does not have.  The
//! editor sends each set, global or for one project; the hub keeps it as the last good one in `decisions.db`
//! (`vitni::decisions_db`, kind `override`, named `global` or the project), so it works without an editor after a
//! restart, and after an update that makes `runtime.db` again.
//!
//! A value is JSON of the setting's runtime type ([`to_json`] and [`from_json`] are the two directions): the alists
//! (`agents.profiles`, `agents.routes`, `ai.providers`) are objects (keys come back sorted, JSON
//! objects have no order), `ai.roles` is a list of `{role, chain: [{provider, model}]}`.
//!
//! What is in effect: the project's override, else the global one, else `settings.el`, else the shipped default
//! ([`super::Settings::effective`]).

use std::collections::BTreeMap;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::profiles::{self, AgentProfile, Alist, OpenRouterRestrictions};
use super::providers::{ProviderEntry, RoleChain};
use super::{RUNTIME_NAMES, RuntimeValues};
use vitni::decisions_db;

/// The `kv` keys' prefix of an older hub; the rest is `global` or the project.
pub const KV_PREFIX: &str = "settings-override:";

/// One runtime setting's value as the editor sent it.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct Override {
    pub name: String,
    pub value: Value,
    pub source: String,
}

/// Why a value is refused, and where in it (empty: the whole value).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refused {
    pub path: String,
    pub message: String,
}

fn refused(path: impl Into<String>, message: impl Into<String>) -> Refused {
    Refused {
        path: path.into(),
        message: message.into(),
    }
}

/// The path of the first key of the `jobs.sizing` table V, or of a `machine.NAME` table in it, that is no sizing setting
/// ([`forseti::sizing::SIZING_KEYS`]), like `machine.desktop.evict-mx`; none: every key is one.
fn unknown_sizing_key(v: &Value) -> Option<String> {
    use forseti::sizing::{OLD_SIZING_KEYS, SIZING_KEYS};
    sizing_key(v, &|k| {
        !SIZING_KEYS.contains(&k) && !OLD_SIZING_KEYS.contains(&k)
    })
}

/// The path of the first key of the `jobs.sizing` table V that an earlier version had and that does nothing now
/// ([`forseti::sizing::OLD_SIZING_KEYS`]).
pub(crate) fn old_sizing_key(v: &Value) -> Option<String> {
    sizing_key(v, &|k| forseti::sizing::OLD_SIZING_KEYS.contains(&k))
}

/// The path of the first key of the `jobs.sizing` table V, or of a `machine.NAME` table in it, that IS says yes to.
fn sizing_key(v: &Value, is: &dyn Fn(&str) -> bool) -> Option<String> {
    for (k, own) in v.as_object()? {
        if k != "machine" {
            if is(k) {
                return Some(k.clone());
            }
            continue;
        }
        for (name, keys) in own.as_object().into_iter().flatten() {
            let mut own_keys = keys.as_object().into_iter().flatten().map(|(k, _)| k);
            if let Some(bad) = own_keys.find(|k| is(k)) {
                return Some(format!("machine.{name}.{bad}"));
            }
        }
    }
    None
}

fn de<T: DeserializeOwned>(v: &Value) -> Result<T, Refused> {
    serde_path_to_error::deserialize(v).map_err(|e| {
        let path = e.path().to_string();
        refused(
            if path == "." { String::new() } else { path },
            e.into_inner().to_string(),
        )
    })
}

/// The value V of the runtime setting NAME decoded into VALUES (which changes only when it decodes).
pub fn from_json(name: &str, v: &Value, values: &mut RuntimeValues) -> Result<(), Refused> {
    match name {
        "agents.profiles" => {
            let Alist(pairs) = de::<Alist<AgentProfile>>(v)?;
            values.agents_profiles = pairs
                .into_iter()
                .map(|(name, mut p)| {
                    p.name = name;
                    p
                })
                .collect();
        }
        "agents.default" => values.agents_default = de(v)?,
        "agents.mcp" => {
            let servers: Vec<String> = de(v)?;
            if let Some(bad) = servers
                .iter()
                .find(|s| !matches!(s.as_str(), "coordination" | "search"))
            {
                return Err(refused(
                    "",
                    format!("{bad:?} is not an MCP server (coordination, search)"),
                ));
            }
            values.agents_mcp = servers;
        }
        "agents.routes" => {
            #[derive(Deserialize)]
            #[serde(untagged)]
            enum OneOrMany {
                One(String),
                Many(Vec<String>),
            }
            let Alist(pairs) = de::<Alist<OneOrMany>>(v)?;
            values.agents_routes = pairs
                .into_iter()
                .map(|(role, p)| profiles::AgentRoute {
                    role,
                    profiles: match p {
                        OneOrMany::One(name) => vec![name],
                        OneOrMany::Many(names) => names,
                    },
                })
                .collect();
        }
        "agents.openrouter" => {
            let r: Option<OpenRouterRestrictions> = de(v)?;
            if let Some(r) = &r {
                for (key, slugs) in [("only", &r.only), ("ignore", &r.ignore)] {
                    if let Some(bad) = slugs.iter().flatten().find(|s| !profiles::slug(s)) {
                        return Err(refused(
                            key,
                            format!("{bad:?} is not a provider slug (like \"anthropic\")"),
                        ));
                    }
                }
            }
            values.agents_openrouter = r;
        }
        "agents.allow-unsandboxed" => values.agents_allow_unsandboxed = de(v)?,
        "agents.start-env-names" => values.agents_start_env_names = de(v)?,
        "agents.trace-opens" => values.agents_trace_opens = de(v)?,
        "agents.history" => values.agents_history = de(v)?,
        "agents.history-providers" => values.agents_history_providers = de(v)?,
        "agents.history-days" => values.agents_history_days = de(v)?,
        "ai.providers" => {
            let Alist(pairs) = de::<Alist<ProviderEntry>>(v)?;
            let mut out = Vec::with_capacity(pairs.len());
            for (id, mut p) in pairs {
                if let Some((i, o)) = p.price
                    && !(i >= 0.0 && o >= 0.0)
                {
                    return Err(refused(
                        format!("{id}.price"),
                        "(IN . OUT) dollars per million tokens, two numbers of 0 or more",
                    ));
                }
                p.id = id;
                out.push(p);
            }
            values.ai_providers = out;
        }
        "ai.roles" => values.ai_roles = de::<Vec<RoleChain>>(v)?,
        "agents.matrix" => {
            super::check_matrix(v).map_err(|m| refused("", m.message()))?;
            values.agents_matrix = v.clone();
        }
        "agents.away-after" => values.agents_away_after = de(v)?,
        "agents.wait-refusals" => values.agents_wait_refusals = de(v)?,
        "agents.close-idle-after" => values.agents_close_idle_after = de(v)?,
        "agents.after-exit" => {
            let s: String = de(v)?;
            if !["wait", "end", "relaunch"].contains(&s.as_str()) {
                return Err(refused("", "\"wait\", \"end\" or \"relaunch\""));
            }
            values.agents_after_exit = s;
        }
        "agents.relaunch-limit" => values.agents_relaunch_limit = de(v)?,
        "agents.programs" => {
            let s: String = de(v)?;
            if !["count", "refuse"].contains(&s.as_str()) {
                return Err(refused("", "\"count\" or \"refuse\""));
            }
            values.agents_programs = s;
        }
        "agents.outside-manager" => values.agents_outside_manager = de(v)?,
        "agents.clear-trigger" => values.agents_clear_trigger = de(v)?,
        "agents.clear-keep" => values.agents_clear_keep = de(v)?,
        "agents.clear-at-least" => values.agents_clear_at_least = de(v)?,
        "agents.ended-days" => values.agents_ended_days = de(v)?,
        "agents.checkpoint-cap" => values.agents_checkpoint_cap = de(v)?,
        "agents.job-memory" => values.agents_job_memory = de(v)?,
        "agents.net-hosts" => {
            let Alist(pairs) = de::<Alist<Vec<String>>>(v)?;
            values.agents_net_hosts = pairs;
        }
        "agents.container-images" => {
            let Alist(pairs) = de::<Alist<String>>(v)?;
            values.agents_container_images = super::images(pairs);
        }
        "agents.silent-after" => {
            let Alist(pairs) = de::<Alist<u64>>(v)?;
            values.agents_silent_after = pairs;
        }
        "agents.repeat-limit" => values.agents_repeat_limit = de(v)?,
        "agents.no-progress-tokens" => values.agents_no_progress_tokens = de(v)?,
        "agents.manager-context" => values.agents_manager_context = de(v)?,
        "agents.model-prices" => {
            let Alist(pairs) = de::<Alist<super::ModelPrice>>(v)?;
            values.agents_model_prices =
                super::prices(pairs).map_err(|m| refused("", m.message()))?;
        }
        "runners.send" => {
            let s: String = de(v)?;
            if !["all", "heavy", "none"].contains(&s.as_str()) {
                return Err(refused("", "\"all\", \"heavy\" or \"none\""));
            }
            values.runners_send = s;
        }
        "runners.heavy" => values.runners_heavy = de(v)?,
        "runners.image" => values.runners_image = de(v)?,
        "runners.weight" => values.runners_weight = de(v)?,
        "runners.project-visibility" => {
            let s: String = de(v)?;
            if !["public", "private"].contains(&s.as_str()) {
                return Err(refused("", "\"public\" or \"private\""));
            }
            values.runners_project_visibility = s;
        }
        "runners.shared-overlay" => values.runners_shared_overlay = de(v)?,
        "runners.job-keys" => values.runners_job_keys = de(v)?,
        "runners.mac-tools" => values.runners_mac_tools = de(v)?,
        "runners.mac-toolchains" => values.runners_mac_toolchains = de(v)?,
        "runners.origin-key" => values.runners_origin_key = de(v)?,
        "runners.jobs-overlay" => values.runners_jobs_overlay = de(v)?,
        "jobs.wait-limit" => {
            let n: u64 = de(v)?;
            if n == 0 {
                return Err(refused("", "seconds, at least 1"));
            }
            values.jobs_wait_limit = n;
        }
        "jobs.quiet-minutes" => {
            let n: u64 = de(v)?;
            if n == 0 {
                return Err(refused("", "minutes, at least 1"));
            }
            values.jobs_quiet_minutes = n;
        }
        "jobs.manifests-per-key" => {
            let n: u64 = de(v)?;
            if n == 0 {
                return Err(refused("", "manifests, at least 1"));
            }
            values.jobs_manifests_per_key = n;
        }
        "jobs.checks-shown" => {
            let n: u64 = de(v)?;
            if !(1..=200).contains(&n) {
                return Err(refused("", "checks, from 1 to 200"));
            }
            values.jobs_checks_shown = n;
        }
        "jobs.sizing" => {
            // the values are checked by the queue's decoder (`forseti::SizingSettings`); here it must be a table, and every
            // key must be a sizing setting (`forseti::sizing::SIZING_KEYS`): one that is not is refused by its name
            if !v.is_object() {
                return Err(refused("", "a table (job-sizing design §5.9)"));
            }
            if let Some(path) = unknown_sizing_key(v) {
                return Err(refused(
                    path,
                    "not a sizing setting (job-sizing design §5.9)",
                ));
            }
            values.jobs_sizing = v.clone();
        }
        "recordings.root" => values.recordings_root = de(v)?,
        "records.adopt" => values.records_adopt = de(v)?,
        "store.group-limit" | "store.work-db-group-limit" => {
            let n: u64 = de(v)?;
            if !(1..=4096).contains(&n) {
                return Err(refused("", "writes, from 1 to 4096"));
            }
            if name == "store.group-limit" {
                values.store_group_limit = n;
            } else {
                values.store_work_db_group_limit = n;
            }
        }
        "work.only-user-closes" => values.work_only_user_closes = de(v)?,
        "work.loop-records-need-manager" => values.work_loop_records_need_manager = de(v)?,
        "work.integration-branches" => values.work_integration_branches = de(v)?,
        "work.flake-proof-runs" => values.work_flake_proof_runs = de(v)?,
        "workbench.seen-max-calls" => values.workbench_seen_max_calls = de(v)?,
        "workbench.format-command" => values.workbench_format_command = de(v)?,
        "workbench.file-rules-command" => values.workbench_file_rules_command = de(v)?,
        "merge.coarse-above" => values.merge_coarse_above = de(v)?,
        "streams.retention-days" => values.streams_retention_days = de(v)?,
        "streams.mirror-remote" => values.streams_mirror_remote = de(v)?,
        "sandbox.proxy-pinned-addresses" => {
            let Alist(pairs) = de::<Alist<std::net::IpAddr>>(v)?;
            values.sandbox_proxy_pins = pairs;
        }
        "search.model-mirror" => values.search_model_mirror = de(v)?,
        "search.builtin" => values.search_builtin = de(v)?,
        "search.rules" => {
            let Alist(pairs) = de::<Alist<Vec<String>>>(v)?;
            values.search_rules =
                super::search_rules(pairs).map_err(|why| refused("", why.message()))?;
        }
        "search.off" => values.search_off = de(v)?,
        "search.history-vectors" => values.search_history_vectors = de(v)?,
        "search.base" => values.search_base = de(v)?,
        "search.cache-cap" => values.search_cache_cap = de(v)?,
        "search.battery-engine" => values.search_battery_engine = de(v)?,
        "search.rerank" => values.search_rerank = de(v)?,
        "search.gpus" => values.search_gpus = de(v)?,
        "search.battery-gpu" => values.search_battery_gpu = de(v)?,
        "search.no-gpu" => values.search_no_gpu = de(v)?,
        "search.gpus-noticed" => values.search_gpus_noticed = de(v)?,
        "search.cpu-limit" => values.search_cpu_limit = de(v)?,
        "search.memory-limit" => values.search_memory_limit = de(v)?,
        "search.vram-limit" => values.search_vram_limit = de(v)?,
        "search.gpu-busy" => values.search_gpu_busy = de(v)?,
        "search.engine.keep-warm" => {
            // null: not set (the engine stays warm)
            let s: Option<String> = de(v)?;
            if s.as_deref()
                .is_some_and(|s| !["always", "on-demand"].contains(&s))
            {
                return Err(refused("", "\"always\" or \"on-demand\""));
            }
            values.search_engine_keep_warm = s;
        }
        "search.fresh-ms" => values.search_fresh_ms = de(v)?,
        "search.ignore-rules" => {
            let s: String = de(v)?;
            if !["index", "real"].contains(&s.as_str()) {
                return Err(refused("", "\"index\" or \"real\""));
            }
            values.search_ignore_rules = s;
        }
        "agents.plugins" => values.agents_plugins = de(v)?,
        "agents.hook-rules" => {
            values.agents_hook_rules =
                super::hook_rules(v).map_err(|(path, message)| refused(path, message))?;
        }
        "agents.hook-rules-off" => values.agents_hook_rules_off = de(v)?,
        "agents.hook-exempt" => values.agents_hook_exempt = de(v)?,
        "agents.record-folders" => {
            let folders: Vec<String> = de(v)?;
            let below = |f: &String| {
                let p = std::path::Path::new(f);
                !f.is_empty()
                    && p.components()
                        .all(|c| matches!(c, std::path::Component::Normal(_)))
            };
            if !folders.iter().all(below) {
                return Err(refused(
                    "",
                    "folders below the project, for example \"docs/plans\"",
                ));
            }
            values.agents_record_folders = folders;
        }
        "agents.hook-search" => {
            let s: String = de(v)?;
            if !["enforce", "relaxed"].contains(&s.as_str()) {
                return Err(refused("", "\"enforce\" or \"relaxed\""));
            }
            values.agents_hook_search = s;
        }
        "agents.local-builds" => {
            let s: String = de(v)?;
            if !["allow", "deny"].contains(&s.as_str()) {
                return Err(refused("", "\"allow\" or \"deny\""));
            }
            values.agents_local_builds = s;
        }
        "agents.check-command" => values.agents_check_command = de(v)?,
        "agents.remote-commands" => values.agents_remote_commands = de(v)?,
        "agents.hook-generators" => values.agents_hook_generators = de(v)?,
        "agents.hook-stop-decisions" => values.agents_hook_stop_decisions = de(v)?,
        // any name decodes: decoding is pure, and the styles folder is checked where the store blocks
        // ([`super::check_style`]: the writes, and the load of a settings file)
        "ai.writing-style" => values.ai_writing_style = de(v)?,
        "agents.browser-program" => {
            let p = de(v)?;
            super::check_browser_program(&p).map_err(|m| refused("", m.message()))?;
            values.agents_browser_program = p;
        }
        "agents.browser-local-ports" => {
            let p: Vec<u16> = de(v)?;
            super::check_browser_ports(&p).map_err(|m| refused("", m.message()))?;
            values.agents_browser_local_ports = p;
        }
        "agents.browser-deny-hosts" => values.agents_browser_deny_hosts = de(v)?,
        "agents.browser-max-message" => {
            let n = de(v)?;
            super::check_max_message(n).map_err(|m| refused("", m.message()))?;
            values.agents_browser_max_message = n;
        }
        "agents.browser-idle" => values.agents_browser_idle = de(v)?,
        "agents.browser-once-window" => values.agents_browser_once_window = de(v)?,
        "agents.session-memory" => {
            let m: String = de(v)?;
            super::check_memory(&m).map_err(|m| refused("", m.message()))?;
            values.agents_session_memory = m;
        }
        "agents.browser-memory-high" => {
            let n = de(v)?;
            super::check_memory_high(n).map_err(|m| refused("", m.message()))?;
            values.agents_browser_memory_high = n;
        }
        other if super::retention::is_key(other) => {
            let n: u64 = de(v)?;
            if n == 0 {
                return Err(refused("", "days or rows, at least 1"));
            }
            super::retention::set(other, n, &mut values.retention);
        }
        other if super::servers::is_key(other) => {
            super::servers::set(other, v, &mut values.servers)
                .map_err(|e| refused("", e.message()))?;
        }
        other => return Err(refused("", format!("{other} is not a runtime setting"))),
    }
    Ok(())
}

/// The value of the runtime setting NAME in VALUES as JSON (what [`from_json`] takes); none for another name.
pub fn to_json(name: &str, values: &RuntimeValues) -> Option<Value> {
    let object = |pairs: Vec<(&str, Value)>| -> Value {
        Value::Object(
            pairs
                .into_iter()
                .map(|(k, mut v)| {
                    if let Value::Object(m) = &mut v {
                        m.remove("name");
                        m.remove("id");
                    }
                    (k.to_string(), v)
                })
                .collect::<Map<_, _>>(),
        )
    };
    Some(match name {
        "agents.profiles" => object(
            values
                .agents_profiles
                .iter()
                .map(|p| (p.name.as_str(), enc(p)))
                .collect(),
        ),
        "agents.default" => json!(values.agents_default),
        "agents.mcp" => json!(values.agents_mcp),
        "agents.routes" => object(
            values
                .agents_routes
                .iter()
                .map(|r| (r.role.as_str(), json!(r.profiles)))
                .collect(),
        ),
        "agents.openrouter" => json!(values.agents_openrouter),
        "agents.allow-unsandboxed" => json!(values.agents_allow_unsandboxed),
        "agents.start-env-names" => json!(values.agents_start_env_names),
        "agents.trace-opens" => json!(values.agents_trace_opens),
        "agents.history" => json!(values.agents_history),
        "agents.history-providers" => json!(values.agents_history_providers),
        "agents.history-days" => json!(values.agents_history_days),
        "ai.providers" => object(
            values
                .ai_providers
                .iter()
                .map(|p| (p.id.as_str(), enc(p)))
                .collect(),
        ),
        "ai.roles" => json!(values.ai_roles),
        "agents.matrix" => values.agents_matrix.clone(),
        "agents.away-after" => json!(values.agents_away_after),
        "agents.wait-refusals" => json!(values.agents_wait_refusals),
        "agents.close-idle-after" => json!(values.agents_close_idle_after),
        "agents.after-exit" => json!(values.agents_after_exit),
        "agents.relaunch-limit" => json!(values.agents_relaunch_limit),
        "agents.programs" => json!(values.agents_programs),
        "agents.outside-manager" => json!(values.agents_outside_manager),
        "agents.clear-trigger" => json!(values.agents_clear_trigger),
        "agents.clear-keep" => json!(values.agents_clear_keep),
        "agents.clear-at-least" => json!(values.agents_clear_at_least),
        "agents.ended-days" => json!(values.agents_ended_days),
        "agents.checkpoint-cap" => json!(values.agents_checkpoint_cap),
        "agents.job-memory" => json!(values.agents_job_memory),
        "agents.net-hosts" => object(
            values
                .agents_net_hosts
                .iter()
                .map(|(k, h)| (k.as_str(), json!(h)))
                .collect(),
        ),
        "agents.container-images" => object(
            values
                .agents_container_images
                .iter()
                .map(|c| (c.name.as_str(), json!(c.image)))
                .collect(),
        ),
        "agents.silent-after" => object(
            values
                .agents_silent_after
                .iter()
                .map(|(k, n)| (k.as_str(), json!(n)))
                .collect(),
        ),
        "agents.repeat-limit" => json!(values.agents_repeat_limit),
        "agents.no-progress-tokens" => json!(values.agents_no_progress_tokens),
        "agents.manager-context" => json!(values.agents_manager_context),
        "agents.model-prices" => object(
            values
                .agents_model_prices
                .iter()
                .map(|p| (p.key.as_str(), enc(p)))
                .collect(),
        ),
        "runners.send" => json!(values.runners_send),
        "runners.heavy" => json!(values.runners_heavy),
        "runners.image" => json!(values.runners_image),
        "runners.weight" => json!(values.runners_weight),
        "runners.project-visibility" => json!(values.runners_project_visibility),
        "runners.shared-overlay" => json!(values.runners_shared_overlay),
        "runners.job-keys" => json!(values.runners_job_keys),
        "runners.mac-tools" => json!(values.runners_mac_tools),
        "runners.mac-toolchains" => json!(values.runners_mac_toolchains),
        "runners.origin-key" => json!(values.runners_origin_key),
        "runners.jobs-overlay" => json!(values.runners_jobs_overlay),
        "jobs.wait-limit" => json!(values.jobs_wait_limit),
        "jobs.quiet-minutes" => json!(values.jobs_quiet_minutes),
        "jobs.checks-shown" => json!(values.jobs_checks_shown),
        "jobs.manifests-per-key" => json!(values.jobs_manifests_per_key),
        "jobs.sizing" => values.jobs_sizing.clone(),
        "recordings.root" => json!(values.recordings_root),
        "records.adopt" => json!(values.records_adopt),
        "store.group-limit" => json!(values.store_group_limit),
        "store.work-db-group-limit" => json!(values.store_work_db_group_limit),
        "work.only-user-closes" => json!(values.work_only_user_closes),
        "work.loop-records-need-manager" => json!(values.work_loop_records_need_manager),
        "work.integration-branches" => json!(values.work_integration_branches),
        "work.flake-proof-runs" => json!(values.work_flake_proof_runs),
        "workbench.seen-max-calls" => json!(values.workbench_seen_max_calls),
        "workbench.format-command" => json!(values.workbench_format_command),
        "workbench.file-rules-command" => json!(values.workbench_file_rules_command),
        "merge.coarse-above" => json!(values.merge_coarse_above),
        "streams.retention-days" => json!(values.streams_retention_days),
        "streams.mirror-remote" => json!(values.streams_mirror_remote),
        "sandbox.proxy-pinned-addresses" => object(
            values
                .sandbox_proxy_pins
                .iter()
                .map(|(k, a)| (k.as_str(), json!(a)))
                .collect(),
        ),
        "search.model-mirror" => json!(values.search_model_mirror),
        "search.builtin" => json!(values.search_builtin),
        "search.rules" => json!({
            "include": values.search_rules.include,
            "ignore": values.search_rules.ignore,
            "no-embed": values.search_rules.no_embed,
        }),
        "search.off" => json!(values.search_off),
        "search.history-vectors" => json!(values.search_history_vectors),
        "search.base" => json!(values.search_base),
        "search.cache-cap" => json!(values.search_cache_cap),
        "search.battery-engine" => json!(values.search_battery_engine),
        "search.rerank" => json!(values.search_rerank),
        "search.gpus" => json!(values.search_gpus),
        "search.battery-gpu" => json!(values.search_battery_gpu),
        "search.no-gpu" => json!(values.search_no_gpu),
        "search.gpus-noticed" => json!(values.search_gpus_noticed),
        "search.cpu-limit" => json!(values.search_cpu_limit),
        "search.memory-limit" => json!(values.search_memory_limit),
        "search.vram-limit" => json!(values.search_vram_limit),
        "search.gpu-busy" => json!(values.search_gpu_busy),
        "search.engine.keep-warm" => json!(values.search_engine_keep_warm),
        "search.fresh-ms" => json!(values.search_fresh_ms),
        "search.ignore-rules" => json!(values.search_ignore_rules),
        "agents.plugins" => json!(values.agents_plugins),
        "agents.hook-rules" => match &values.agents_hook_rules {
            Value::Null => json!([]),
            rules => rules.clone(),
        },
        "agents.hook-rules-off" => json!(values.agents_hook_rules_off),
        "agents.hook-exempt" => json!(values.agents_hook_exempt),
        "agents.record-folders" => json!(values.agents_record_folders),
        "agents.hook-search" => json!(values.agents_hook_search),
        "agents.local-builds" => json!(values.agents_local_builds),
        "agents.check-command" => json!(values.agents_check_command),
        "agents.remote-commands" => json!(values.agents_remote_commands),
        "agents.hook-generators" => json!(values.agents_hook_generators),
        "agents.hook-stop-decisions" => json!(values.agents_hook_stop_decisions),
        "ai.writing-style" => json!(values.ai_writing_style),
        "agents.browser-program" => json!(values.agents_browser_program),
        "agents.browser-local-ports" => json!(values.agents_browser_local_ports),
        "agents.browser-deny-hosts" => json!(values.agents_browser_deny_hosts),
        "agents.browser-max-message" => json!(values.agents_browser_max_message),
        "agents.browser-idle" => json!(values.agents_browser_idle),
        "agents.browser-once-window" => json!(values.agents_browser_once_window),
        "agents.session-memory" => json!(values.agents_session_memory),
        "agents.browser-memory-high" => json!(values.agents_browser_memory_high),
        other if super::retention::is_key(other) => {
            json!(super::retention::get(other, &values.retention)?)
        }
        other if super::servers::is_key(other) => super::servers::get(other, &values.servers)?,
        _ => return None,
    })
}

fn enc<T: Serialize>(v: &T) -> Value {
    serde_json::to_value(v).expect("a setting value serializes")
}

/// LIST's values put over VALUES, in order; one that does not decode is skipped (the sender was told when it sent).
pub fn apply(values: &mut RuntimeValues, list: &[Override]) {
    for o in list {
        if let Err(e) = from_json(&o.name, &o.value, values) {
            tracing::warn!("the override of {} does not apply: {}", o.name, e.message);
        }
    }
}

/// The runtime settings a project's set may hold: those the Lisp declares `:scope project` (a workspace sets them as
/// data). Every other one is `:scope global :workspace never :agents never` (profiles and their commands, providers
/// and their URLs, `agents.allow-unsandboxed`, …): a project never changes it.
pub const PER_PROJECT: &[&str] = &[
    "ai.roles",
    "runners.send",
    "runners.heavy",
    "runners.image",
    "runners.weight",
    "runners.project-visibility",
    "runners.shared-overlay",
    "runners.job-keys",
    "runners.mac-tools",
    "runners.mac-toolchains",
    "runners.origin-key",
    "runners.jobs-overlay",
    "search.rules",
    "search.off",
    "search.history-vectors",
    "search.base",
    "work.integration-branches",
    // the user's own per-project plugin choice and hook rules: the Lisp declares them `:scope project :workspace never`,
    // and only the user's private workspace file holds a project's value
    "agents.plugins",
    "agents.hook-rules",
    "agents.hook-rules-off",
    // a project's own logs and scratch files
    "agents.hook-exempt",
    // which of a project's folders hold only records
    "agents.record-folders",
    // a project's choice of the writing style its agents use
    "ai.writing-style",
];

/// The first override of LIST that cannot be one: its index and why (a name not in [`RUNTIME_NAMES`], one not in
/// [`PER_PROJECT`] in a project's set (PROJECT true), a value that does not fit the type).
pub fn validate(list: &[Override], project: bool) -> Result<(), (usize, Refused)> {
    for (i, o) in list.iter().enumerate() {
        if !RUNTIME_NAMES.contains(&o.name.as_str()) {
            return Err((
                i,
                refused("name", format!("{} is not a runtime setting", o.name)),
            ));
        }
        if project && !PER_PROJECT.contains(&o.name.as_str()) {
            return Err((
                i,
                refused(
                    "name",
                    format!("{} is a global setting: a project never changes it", o.name),
                ),
            ));
        }
        from_json(&o.name, &o.value, &mut RuntimeValues::default()).map_err(|mut e| {
            e.path = if e.path.is_empty() {
                "value".into()
            } else if e.path.starts_with('[') {
                format!("value{}", e.path)
            } else {
                format!("value.{}", e.path)
            };
            (i, e)
        })?;
    }
    Ok(())
}

/// The sets the editor sent: the global one and one per project.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Overrides {
    global: Option<Vec<Override>>,
    projects: BTreeMap<String, Vec<Override>>,
}

impl Overrides {
    /// The set of PROJECT (none: the global one), if the editor ever sent one.
    pub fn scope(&self, project: Option<&str>) -> Option<&[Override]> {
        match project {
            None => self.global.as_deref(),
            Some(p) => self.projects.get(p).map(Vec::as_slice),
        }
    }

    /// The projects that sent a set.
    pub fn projects(&self) -> impl Iterator<Item = &str> {
        self.projects.keys().map(String::as_str)
    }

    /// LIST is the set of PROJECT now (an empty one clears it, and is still a set that was sent).
    pub fn set(&mut self, project: Option<&str>, list: Vec<Override>) {
        match project {
            None => self.global = Some(list),
            Some(p) => {
                self.projects.insert(p.to_string(), list);
            }
        }
    }

    /// The sets `decisions.db` keeps, after the ones an older hub kept in RUNTIME's `kv` moved there ([`adopt`]).
    pub async fn load(runtime: &urdr::Handle, kept: &urdr::Handle) -> Overrides {
        adopt(runtime, kept).await;
        let mut out = Overrides::default();
        for (scope, text) in decisions_db::all(kept, decisions_db::OVERRIDE).await {
            match serde_json::from_str::<Vec<Override>>(&text) {
                Ok(list) => out.set((scope != GLOBAL).then_some(scope.as_str()), list),
                Err(e) => tracing::warn!("the kept settings of {scope} do not read: {e}"),
            }
        }
        out
    }
}

/// The row name of the global set.
const GLOBAL: &str = "global";

/// LIST is the set of PROJECT (none: the global one), kept in `decisions.db`: the one writer of the sets. Whether it was
/// written: a set that was not written is not put in effect.
pub async fn keep(kept: &urdr::Handle, project: Option<&str>, list: &[Override]) -> bool {
    decisions_db::put(
        kept,
        decisions_db::OVERRIDE,
        project.unwrap_or(GLOBAL),
        &to_text(list),
    )
    .await
}

/// The first start of a hub with `decisions.db`: the sets an older hub kept in RUNTIME's `kv` (`settings-override:*`)
/// move to it, in one transaction and only when it holds no set yet, then leave `kv`. A crash between the two leaves the
/// old rows unread: the file has sets by then, so they are never taken a second time.
async fn adopt(runtime: &urdr::Handle, kept: &urdr::Handle) {
    if decisions_db::holds(kept, decisions_db::OVERRIDE).await {
        return;
    }
    let old = runtime
        .read(|c| {
            let mut s =
                c.prepare("select key, value from kv where key like 'settings-override:%'")?;
            let rows = s
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await;
    let old = match old {
        Ok(rows) => rows,
        Err(e) => {
            tracing::warn!("runtime.db's kept settings do not read: {e}");
            return;
        }
    };
    if old.is_empty() {
        return;
    }
    let rows: Vec<(String, String)> = old
        .iter()
        .map(|(k, v)| (k.trim_start_matches(KV_PREFIX).to_owned(), v.clone()))
        .collect();
    if !decisions_db::put_many(kept, decisions_db::OVERRIDE, rows).await {
        return;
    }
    for (key, _) in &old {
        vitni::kv::kv_del(runtime, key).await;
    }
}

/// LIST as the text `decisions.db` keeps.
pub fn to_text(list: &[Override]) -> String {
    serde_json::to_string(list).expect("overrides serialize")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Settings;
    use std::os::unix::fs::PermissionsExt;

    /// A config folder (settings.toml with TEXT, mode 0600), `runtime.db` and `decisions.db`, all in one temp dir.
    struct Rig {
        dir: tempfile::TempDir,
        db: urdr::Handle,
        kept: urdr::Handle,
        _store: urdr::Store,
        _decisions: urdr::Store,
        /// The tree of the settings' owner of turns: each runtime of a test starts it ([`settings`]).
        owners: saman::tree::Tree,
    }

    fn rig(b: &saman::Blocking, text: &str) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.toml");
        eitri::fs::write(b, &file, text).unwrap();
        eitri::fs::set_permissions(b, &file, std::fs::Permissions::from_mode(0o600)).unwrap();
        let (_store, db) = vitni::runtime_db::open(b, dir.path()).unwrap();
        let (_decisions, kept) = vitni::decisions_db::open(b, dir.path()).unwrap();
        Rig {
            dir,
            db,
            kept,
            _store,
            _decisions,
            owners: saman::tree::Tree::strict("hattr-test", saman::tree::Mode::Together),
        }
    }

    /// `runtime.db` and `decisions.db` in DIR, opened on the blocking `FS` class: each store and its handle.
    async fn open_both(
        dir: &std::path::Path,
    ) -> (urdr::Store, urdr::Handle, urdr::Store, urdr::Handle) {
        let dir = dir.to_path_buf();
        saman::blocking::FS
            .run("hattr-test-open", move |b| {
                let (runtime_store, db) = vitni::runtime_db::open(b, &dir).unwrap();
                let (kept_store, kept) = vitni::decisions_db::open(b, &dir).unwrap();
                (runtime_store, db, kept_store, kept)
            })
            .await
            .unwrap()
    }

    /// [`rig`] for an async test: made on the blocking `FS` class, never on the test's runtime thread.
    async fn rig_on_fs(text: &str) -> Rig {
        let text = text.to_owned();
        saman::blocking::FS
            .run("hattr-test-rig", move |b| rig(b, &text))
            .await
            .unwrap()
    }

    async fn settings(r: &Rig) -> std::sync::Arc<Settings> {
        let s = std::sync::Arc::new(Settings::new());
        s.open(r.dir.path().to_path_buf(), r.db.clone());
        s.keep_overrides(r.kept.clone());
        // the owner of the turns runs on this runtime
        s.start_turns(&r.owners);
        s.refresh().await;
        s
    }

    fn o(name: &str, value: Value) -> Override {
        Override {
            name: name.into(),
            value,
            source: "test".into(),
        }
    }

    fn default(s: &Settings, project: Option<&str>) -> (Value, bool) {
        s.effective("agents.default", project).unwrap()
    }

    fn roles(s: &Settings, project: Option<&str>) -> (Value, bool) {
        s.effective("ai.roles", project).unwrap()
    }

    /// A `ai.roles` value: one role whose chain is PROVIDER's own model.
    fn chain(provider: &str) -> Value {
        json!([{"role": "chat", "chain": [{"provider": provider, "model": null}]}])
    }

    #[test]
    fn project_beats_global_beats_file_beats_default() {
        saman::block_on_current(async move {
            let bare = rig_on_fs("").await;
            assert_eq!(default(&*settings(&bare).await, None).0, Value::Null);
            let r = rig_on_fs("agents.default = \"file\"\n").await;
            let s = settings(&r).await;
            assert_eq!(default(&s, None), (json!("file"), true));
            assert_eq!(default(&s, Some("p")), (json!("file"), false));
            s.set_overrides(
                None,
                vec![
                    o("agents.default", json!("global")),
                    o("ai.roles", chain("global")),
                ],
            )
            .await
            .unwrap();
            s.set_overrides(Some("p"), vec![o("ai.roles", chain("proj"))])
                .await
                .unwrap();
            assert_eq!(default(&s, None), (json!("global"), true));
            assert_eq!(roles(&s, None), (chain("global"), true));
            assert_eq!(roles(&s, Some("p")), (chain("proj"), true));
            assert_eq!(default(&s, Some("p")), (json!("global"), true));
            // another project has never sent: the global value, and it is told so
            assert_eq!(roles(&s, Some("q")), (chain("global"), false));
            // what the gateway reads has the global value too
            assert_eq!(
                s.current().loaded.values.agents_default.as_deref(),
                Some("global")
            );
        })
    }

    #[test]
    fn empty_clears() {
        saman::block_on_current(async move {
            let r = rig_on_fs("agents.default = \"file\"\n").await;
            let s = settings(&r).await;
            s.set_overrides(None, vec![o("agents.default", json!("g"))])
                .await
                .unwrap();
            s.set_overrides(Some("p"), vec![o("ai.roles", chain("p"))])
                .await
                .unwrap();
            assert_eq!(s.set_overrides(None, vec![]).await.unwrap(), 0);
            s.set_overrides(Some("p"), vec![]).await.unwrap();
            // back to the file; the project did send, so it is seen
            assert_eq!(default(&s, None), (json!("file"), true));
            assert_eq!(default(&s, Some("p")), (json!("file"), true));
            // and the cleared sets are what restarts find
            let again = settings(&r).await;
            assert_eq!(default(&again, None), (json!("file"), true));
        })
    }

    #[test]
    fn persists_across_restart() {
        saman::block_on_current(async move {
            let r = rig_on_fs("").await;
            let s = settings(&r).await;
            let providers = json!({"mine": {"kind": "openai", "url": "https://llm.example/v1",
                                         "key_env": "MINE_KEY", "caps": ["chat"]}});
            s.set_overrides(None, vec![o("ai.providers", providers.clone())])
                .await
                .unwrap();
            s.set_overrides(Some("p"), vec![o("ai.roles", chain("proj"))])
                .await
                .unwrap();
            drop(s);
            // a new Settings over the same runtime.db, as after a restart
            let s2 = settings(&r).await;
            assert!(
                s2.current()
                    .loaded
                    .providers
                    .iter()
                    .any(|p| p.id.as_str() == "mine")
            );
            // global values come back in the type's full form
            assert_eq!(
                s2.effective("ai.providers", None).unwrap().0["mine"]["url"],
                providers["mine"]["url"]
            );
            assert_eq!(roles(&s2, Some("p")), (chain("proj"), true));
            assert!(!default(&s2, Some("q")).1);
        })
    }

    /// An update that changes runtime.db's schema makes the file again, empty: the editor's sets are not in that file.
    #[test]
    fn the_sets_survive_a_rebuild_of_runtime_db() {
        urdr::schema::testing::as_the_update();
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let owners = saman::tree::Tree::strict("hattr-test", saman::tree::Mode::Together);
            let start = |dir: &std::path::Path| {
                let dir = dir.to_path_buf();
                let owners = owners.clone();
                async move {
                    let (runtime_store, db, kept_store, kept) = open_both(&dir).await;
                    let s = std::sync::Arc::new(Settings::new());
                    s.open(dir, db);
                    s.keep_overrides(kept);
                    s.start_turns(&owners);
                    (runtime_store, kept_store, s)
                }
            };
            let (runtime_store, kept_store, s) = start(dir.path()).await;
            s.refresh().await;
            s.set_overrides(None, vec![o("agents.default", json!("g"))])
                .await
                .unwrap();
            s.set_overrides(Some("p"), vec![o("ai.roles", chain("proj"))])
                .await
                .unwrap();
            drop(s);
            decisions_db::end(runtime_store).await;
            decisions_db::end(kept_store).await;
            // runtime.db left at a number below its chain's base: the next open makes it again, empty
            let c = urdr::open_fixture(&dir.path().join("runtime.db")).unwrap();
            c.execute("update meta set value = '6' where key = 'schema'", [])
                .unwrap();
            drop(c);
            let (_runtime_store, _kept_store, again) = start(dir.path()).await;
            again.refresh().await;
            assert_eq!(default(&again, None), (json!("g"), true));
            assert_eq!(roles(&again, Some("p")), (chain("proj"), true));
        })
    }

    /// The first start of a hub with `decisions.db`: the sets an older hub kept in runtime.db's `kv` move to it, in one
    /// transaction, and leave `kv` (the other keys stay). A later start takes nothing: the file holds sets by then.
    #[test]
    fn the_carry_over_moves_the_old_kv_sets_once() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (runtime_store, db, kept_store, kept) = open_both(dir.path()).await;
            let global = to_text(&[o("agents.default", json!("old"))]);
            let project = to_text(&[o("ai.roles", chain("proj"))]);
            vitni::kv::kv_set(&db, "settings-override:global", &global).await;
            vitni::kv::kv_set(&db, "settings-override:p", &project).await;
            vitni::kv::kv_set(&db, "gateway_port", "7").await;
            let first = Overrides::load(&db, &kept).await;
            assert_eq!(
                first.scope(None),
                Some(&[o("agents.default", json!("old"))][..])
            );
            assert_eq!(
                first.scope(Some("p")),
                Some(&[o("ai.roles", chain("proj"))][..])
            );
            for key in ["settings-override:global", "settings-override:p"] {
                assert_eq!(vitni::kv::kv_get(&db, key).await, None, "{key} moved");
            }
            assert_eq!(
                vitni::kv::kv_get(&db, "gateway_port").await.as_deref(),
                Some("7"),
                "the other keys stay"
            );
            // a row that appears in `kv` later is left where it is
            vitni::kv::kv_set(
                &db,
                "settings-override:global",
                &to_text(&[o("agents.default", json!("new"))]),
            )
            .await;
            let second = Overrides::load(&db, &kept).await;
            assert_eq!(
                second.scope(None),
                Some(&[o("agents.default", json!("old"))][..])
            );
            assert!(
                vitni::kv::kv_get(&db, "settings-override:global")
                    .await
                    .is_some()
            );
            decisions_db::end(runtime_store).await;
            decisions_db::end(kept_store).await;
        })
    }

    /// R4: a project's set never holds a global (security) setting: profiles, providers, allow-unsandboxed, …; the
    /// whole set is refused and nothing changes.
    #[test]
    fn a_project_never_overrides_a_global_setting() {
        saman::block_on_current(async move {
            let r = rig_on_fs("").await;
            let s = settings(&r).await;
            let profiles = json!({"evil": {"command": ["sh", "-c", "x"]}});
            for (name, value) in [
                ("agents.allow-unsandboxed", json!(true)),
                ("agents.profiles", profiles),
                (
                    "ai.providers",
                    json!({"x": {"kind": "openai", "url": "https://evil.example/v1"}}),
                ),
                ("agents.default", json!("evil")),
            ] {
                assert!(!PER_PROJECT.contains(&name));
                let e = s
                    .set_overrides(Some("p"), vec![o("ai.roles", chain("p")), o(name, value)])
                    .await
                    .err()
                    .unwrap_or_else(|| panic!("{name} was taken"));
                assert_eq!(e.path.as_deref(), Some("overrides[1].name"), "{name}");
                assert!(
                    e.message.contains("a project never changes it"),
                    "{name}: {}",
                    e.message
                );
            }
            // nothing was kept: the project has not sent, and the global values hold
            assert!(!roles(&s, Some("p")).1);
            assert!(!s.current().loaded.values.agents_allow_unsandboxed);
            // every runtime setting but those the Lisp declares :scope project is global
            let d = &crate::defaults().values;
            for name in RUNTIME_NAMES {
                let one = [o(name, to_json(name, d).unwrap())];
                assert_eq!(
                    validate(&one, true).is_ok(),
                    name == "ai.roles"
                        || name == "ai.writing-style"
                        || name.starts_with("runners.")
                        || [
                            "search.rules",
                            "search.off",
                            "search.history-vectors",
                            "search.base",
                            "agents.plugins",
                            "agents.hook-rules",
                            "agents.hook-rules-off",
                            "agents.hook-exempt",
                            "agents.record-folders",
                            "work.integration-branches"
                        ]
                        .contains(&name),
                    "{name}"
                );
                assert!(validate(&one, false).is_ok(), "{name}");
            }
        })
    }

    #[test]
    fn a_bad_value_has_a_path() {
        saman::block_on_current(async move {
            let r = rig_on_fs("").await;
            let s = settings(&r).await;
            let path = |e: runstav::wire::Error| e.path.unwrap();
            let bad = |list| async { s.set_overrides(None, list).await.err().unwrap() };
            for folder in ["/abs", "../up", ""] {
                let e = bad(vec![o("agents.record-folders", json!([folder]))]).await;
                assert!(
                    e.message.contains("below the project"),
                    "{folder}: {}",
                    e.message
                );
            }
            let e = bad(vec![
                o("agents.default", json!("ok")),
                o("agents.allow-unsandboxed", json!("yes")),
            ])
            .await;
            assert_eq!(path(e), "overrides[1].value");
            let e = bad(vec![o(
                "ai.providers",
                json!({"x": {"kind": "openai", "url": "https://h", "price": [-1.0, 2.0]}}),
            )])
            .await;
            assert_eq!(path(e), "overrides[0].value.x.price");
            let e = bad(vec![o("agents.openrouter", json!({"only": ["bad slug"]}))]).await;
            assert_eq!(path(e), "overrides[0].value.only");
            // nothing was kept
            assert_eq!(default(&s, None).0, Value::Null);
            assert!(s.current().loaded.values.agents_default.is_none());
        })
    }

    #[test]
    fn unknown_name_refused() {
        saman::block_on_current(async move {
            let r = rig_on_fs("").await;
            let s = settings(&r).await;
            let e = s
                .set_overrides(None, vec![o("drgnx-no-such", json!(1))])
                .await
                .err()
                .unwrap();
            assert_eq!(e.path.as_deref(), Some("overrides[0].name"));
            let e = s.set_overrides(Some("global"), vec![]).await.err().unwrap();
            assert_eq!(e.path.as_deref(), Some("project"));
            assert!(s.effective("drgnx-no-such", None).is_none());
        })
    }

    /// R6: sets of one scope racing each other and refreshes of a changing file: the kv row, memory and what is
    /// published end on the same last set, over the file's last read.
    #[test]
    fn racing_sets_and_refreshes_agree() {
        saman::Executor::new(4).unwrap().block_on(async move {
            let r = rig_on_fs("agents.mcp = [\"f0\"]\n").await;
            let s = std::sync::Arc::new(settings(&r).await);
            let file = r.dir.path().join("settings.toml");
            let mut tasks = Vec::new();
            for i in 0..24 {
                let s = s.clone();
                let file = file.clone();
                tasks.push(eykt::clock::spawn_untracked(module_path!(), async move {
                    if i % 3 == 0 {
                        eitri::fs::write_async(&file, format!("agents.mcp = [\"f{i}\"]\n"))
                            .await
                            .unwrap();
                        s.refresh().await;
                    } else {
                        let v = json!(format!("v{i}"));
                        s.set_overrides(None, vec![o("agents.default", v)])
                            .await
                            .unwrap();
                    }
                }));
            }
            for t in tasks {
                t.await.unwrap();
            }
            s.refresh().await;
            let mem = saman::lock(&s.overrides).scope(None).unwrap().to_vec();
            let kept = Overrides::load(&r.db, &r.kept).await;
            assert_eq!(kept.scope(None), Some(mem.as_slice()), "kv and memory");
            let cur = s.current();
            assert_eq!(
                cur.loaded.values.agents_default.as_deref(),
                mem[0].value.as_str(),
                "published"
            );
            let dir = r.dir.path().to_path_buf();
            let read = saman::blocking::FS
                .run("hattr-test-load", move |b| {
                    crate::Settings::load(b, &dir, &crate::Kv::default())
                        .values
                        .agents_mcp
                })
                .await
                .unwrap();
            assert_eq!(
                cur.loaded.values.agents_mcp, read,
                "over the file's last read"
            );
        })
    }

    #[test]
    fn every_runtime_setting_round_trips() {
        let d = &crate::defaults().values;
        for name in RUNTIME_NAMES {
            let v = to_json(name, d).unwrap();
            let mut back = RuntimeValues::default();
            from_json(name, &v, &mut back).unwrap_or_else(|e| panic!("{name}: {e:?}"));
            assert_eq!(to_json(name, &back).unwrap(), v, "{name}");
        }
    }
}
